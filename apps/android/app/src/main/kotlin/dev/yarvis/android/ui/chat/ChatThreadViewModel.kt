package dev.yarvis.android.ui.chat

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dev.yarvis.android.api.ChatApi
import dev.yarvis.android.api.ChatMessage
import dev.yarvis.android.api.McpToolsApi
import dev.yarvis.android.api.ProviderInfo
import dev.yarvis.android.api.ReauthCancelledException
import dev.yarvis.android.api.ToolActivity
import dev.yarvis.android.api.TurnSource
import dev.yarvis.android.data.ChatModelPrefs
import dev.yarvis.android.data.ChatTurns
import dev.yarvis.android.data.PendingApproval
import dev.yarvis.android.ui.tools.PromptTools
import dev.yarvis.android.ui.tools.toolChangedMessage
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import java.util.UUID

data class ThreadMessage(
    val role: String,
    val content: String,
    val toolCalls: List<ToolActivity> = emptyList(),
    /** Transcribed rather than typed, so a word that looks wrong was probably misheard. */
    val spoken: Boolean = false,
    /** A scheduled task's prompt: stored with the user role, but the assistant wrote it. */
    val scheduledTask: Boolean = false,
)

data class ThreadState(
    val sessionId: String? = null,
    val messages: List<ThreadMessage> = emptyList(),
    val loading: Boolean = false,
    /** The thread's turn: running, or failed and waiting for a retry. */
    val turn: ChatTurns.Turn? = null,
    val providers: List<ProviderInfo> = emptyList(),
    val provider: String = "",
    val model: String = "",
    val error: String? = null,
    /** Something the user did, such as stopping a turn. Shown without alarm. */
    val notice: String? = null,
    /** The artifact shown over the messages, if any. */
    val openArtifact: String? = null,
    /** The approval whose "always allow" is being saved. */
    val allowing: String? = null,
) {
    val running: Boolean get() = turn?.running == true

    /** The reply so far, while a turn runs. */
    val streaming: String? get() = turn?.takeIf { it.running }?.reply
    val activity: List<ToolActivity> get() = turn?.takeIf { it.running }?.activity.orEmpty()
    val approvals: List<PendingApproval> get() = turn?.approvals.orEmpty()

    /** Why the last turn failed; the thread offers a retry. */
    val failure: String? get() = turn?.failure

    /**
     * The turn's message, shown until the saved thread has it. A retry is
     * collapsed onto the user row the server already saved, so it isn't shown twice.
     */
    val pendingMessage: String?
        get() = turn?.text?.takeUnless(messages::endsWithUser)

    /**
     * Every message on screen, the running turn's included. The list keys its
     * rows by position, so a reply must finish in the position it streamed in,
     * or it blanks while its text is parsed again.
     */
    val shownMessages: List<ThreadMessage>
        get() = messages + listOfNotNull(
            pendingMessage?.let { ThreadMessage("user", it, spoken = turn?.source == TurnSource.Voice) },
            turn?.takeIf { it.running }?.replyMessage(),
        )
}

/**
 * One chat thread: its history, plus the turn [ChatTurns] runs for it. The
 * turn outlives this view model, so leaving the thread doesn't stop it and
 * reopening the thread shows it still going. [threadKey] finds the turn: the
 * session id, or the "new chat" key for a thread that starts with the first
 * message, until that message creates the session.
 */
class ChatThreadViewModel(
    private val api: ChatApi,
    private val tools: McpToolsApi,
    private val prefs: ChatModelPrefs,
    private val turns: ChatTurns,
    private val writes: CoroutineScope,
    sessionId: String?,
    private val threadKey: String = sessionId ?: "new:${UUID.randomUUID()}",
) : ViewModel() {
    private val _state = MutableStateFlow(ThreadState(sessionId = sessionId, loading = sessionId != null))
    val state: StateFlow<ThreadState> = _state.asStateFlow()

    /** The rating and server trust of the tool the front approval is about. */
    val promptTools = PromptTools(tools, viewModelScope, writes)

    // Set by [stop], so the turn's end shows the stop notice instead of a reply.
    private var stopping = false

    init {
        viewModelScope.launch { loadProviders() }
        if (sessionId != null) viewModelScope.launch { loadMessages(sessionId) }
        viewModelScope.launch { turns.turn(threadKey).collect(::onTurn) }
    }

    private suspend fun loadProviders() {
        try {
            val providers = api.providers()
            val saved = prefs.load()
            val chosen = providers.firstOrNull { it.id == saved?.provider }
                ?: providers.firstOrNull { it.available }
                ?: providers.firstOrNull()
            val model = chosen?.models?.firstOrNull { it.id == saved?.model }?.id ?: chosen?.models?.firstOrNull()?.id
            _state.update { it.copy(providers = providers, provider = chosen?.id.orEmpty(), model = model.orEmpty()) }
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            _state.update { it.copy(error = "Couldn't load models: ${e.message}") }
        }
    }

    private suspend fun loadMessages(sessionId: String) {
        try {
            val messages = api.messages(sessionId).map { it.toThreadMessage() }
            _state.update { it.copy(messages = messages, loading = false) }
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            _state.update { it.copy(loading = false, error = "Couldn't load the chat: ${e.message}") }
        }
    }

    private fun onTurn(turn: ChatTurns.Turn?) {
        val previous = _state.value.turn
        val asked = _state.value.approvals.firstOrNull()
        _state.update { it.copy(turn = turn, sessionId = turn?.sessionId ?: it.sessionId) }
        val asks = _state.value.approvals.firstOrNull()
        if (asks?.id != asked?.id) promptTools.show(setOfNotNull(asks?.mcpTool))
        if (previous?.running != true) return
        when {
            turn == null && stopping -> {
                stopping = false
                // The server saves nothing for a stopped turn, so the partial reply goes too.
                keepMessage(previous, reply = false)
                _state.update { it.copy(notice = "Turn stopped. Nothing was saved for it.") }
            }
            turn == null -> {
                // Shown at once, then replaced by the saved thread.
                keepMessage(previous, reply = true)
                reload()
            }
            // The server saved the user's message before the turn failed.
            !turn.running -> reload()
        }
    }

    private fun keepMessage(turn: ChatTurns.Turn, reply: Boolean) = _state.update { s ->
        val user = if (s.messages.endsWithUser(turn.text)) emptyList() else listOf(ThreadMessage("user", turn.text, spoken = turn.source == TurnSource.Voice))
        s.copy(messages = s.messages + user + listOfNotNull(if (reply) turn.replyMessage() else null))
    }

    private fun reload() {
        val sessionId = _state.value.sessionId ?: return
        viewModelScope.launch { loadMessages(sessionId) }
    }

    fun chooseModel(provider: String, model: String) {
        _state.update { it.copy(provider = provider, model = model) }
        viewModelScope.launch { prefs.save(provider, model) }
    }

    fun openArtifact(id: String) = _state.update { it.copy(openArtifact = id) }

    fun closeArtifact() = _state.update { it.copy(openArtifact = null) }

    fun dismissMessage() = _state.update { it.copy(error = null, notice = null) }

    /** Returns false when nothing was sent, such as while a turn runs. */
    fun send(text: String, source: TurnSource? = null): Boolean {
        val message = text.trim()
        val before = _state.value
        if (message.isEmpty() || before.running) return false
        if (before.provider.isEmpty() || before.model.isEmpty()) {
            _state.update { it.copy(error = "No chat model is set up on the server.") }
            return false
        }
        _state.update { it.copy(error = null, notice = null) }
        return turns.send(threadKey, before.sessionId, message, before.provider, before.model, source)
    }

    /**
     * Sends a failed turn's message again. The server collapses it onto the
     * user row it already saved, so the thread doesn't get the message twice.
     * A spoken turn stays spoken: sent as typed, it would skip its approvals.
     */
    fun retry() {
        val failed = _state.value.turn?.takeIf { !it.running } ?: return
        send(failed.text, failed.source)
    }

    /** Stops the running turn. Leaving the thread doesn't; only this does. */
    fun stop() {
        stopping = true
        if (!turns.stop(threadKey)) stopping = false
    }

    fun answerApproval(approval: PendingApproval, approved: Boolean) {
        writes.launch { sendAnswer(approval, approved) }
    }

    /**
     * Stops asking about the approval's tool, then approves this call. A tool
     * that changed since the prompt was shown isn't the one the user decided
     * about, so its call keeps waiting too.
     */
    fun alwaysAllow(approval: PendingApproval, headsDownToo: Boolean) {
        val tool = approval.mcpTool ?: return
        if (_state.value.allowing != null) return
        _state.update { it.copy(allowing = approval.id, error = null) }
        writes.launch {
            try {
                val unsaved = try {
                    if (!tools.allowTool(tool, chat = true, headsDown = headsDownToo)) {
                        _state.update { it.copy(error = toolChangedMessage(approval.name)) }
                        promptTools.reload()
                        return@launch
                    }
                    null
                } catch (e: CancellationException) {
                    throw e
                } catch (_: ReauthCancelledException) {
                    // The approval stays in the bar for another try.
                    return@launch
                } catch (e: Exception) {
                    e.message ?: "no answer from the server"
                }
                if (sendAnswer(approval, approved = true) && unsaved != null) {
                    _state.update { it.copy(error = "Approved this call, but \"always allow\" wasn't saved: $unsaved") }
                }
            } finally {
                _state.update { it.copy(allowing = null) }
            }
        }
    }

    /** Returns whether the server took the answer. */
    private suspend fun sendAnswer(approval: PendingApproval, approved: Boolean): Boolean {
        try {
            val delivered = api.answerToolApproval(approval.id, approved)
            turns.dropApproval(threadKey, approval.id)
            if (!delivered) _state.update { it.copy(error = "${approval.name} was already answered or had timed out.") }
            return delivered
        } catch (e: CancellationException) {
            throw e
        } catch (_: ReauthCancelledException) {
            // The approval stays in the bar for another try.
        } catch (e: Exception) {
            _state.update { it.copy(error = "Couldn't send the answer: ${e.message}") }
        }
        return false
    }
}

/** The reply so far, or null before the turn has text or tool calls to show. */
private fun ChatTurns.Turn.replyMessage() =
    if (reply.isEmpty() && activity.isEmpty()) null else ThreadMessage("assistant", reply, activity)

private fun List<ThreadMessage>.endsWithUser(text: String) = lastOrNull()?.let { it.role == "user" && it.content == text } == true

private fun ChatMessage.toThreadMessage() = ThreadMessage(
    role,
    content,
    toolCalls.orEmpty(),
    spoken = metadata?.source == "voice",
    scheduledTask = metadata?.isScheduledTask == true,
)

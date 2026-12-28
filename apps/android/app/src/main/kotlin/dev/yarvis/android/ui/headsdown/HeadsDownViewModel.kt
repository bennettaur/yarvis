package dev.yarvis.android.ui.headsdown

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dev.yarvis.android.api.AttentionItem
import dev.yarvis.android.api.HeadsDownAnswer
import dev.yarvis.android.api.HeadsDownApi
import dev.yarvis.android.api.HeadsDownControl
import dev.yarvis.android.api.HeadsDownConversation
import dev.yarvis.android.api.HeadsDownMessage
import dev.yarvis.android.api.HeadsDownPass
import dev.yarvis.android.api.HeadsDownQuestion
import dev.yarvis.android.api.HeadsDownRoutine
import dev.yarvis.android.api.HeadsDownRoutines
import dev.yarvis.android.api.HeadsDownStatus
import dev.yarvis.android.api.McpToolsApi
import dev.yarvis.android.api.PassMessage
import dev.yarvis.android.api.ReauthCancelledException
import dev.yarvis.android.api.ReviewStream
import dev.yarvis.android.api.Scorecard
import dev.yarvis.android.api.SeenTool
import dev.yarvis.android.api.UnauthorizedException
import dev.yarvis.android.api.WorkStream
import dev.yarvis.android.api.WorkStreamShip
import dev.yarvis.android.api.WorkspaceSummary
import dev.yarvis.android.data.AttentionRepository
import dev.yarvis.android.ui.tools.PromptTool
import dev.yarvis.android.ui.tools.PromptTools
import dev.yarvis.android.ui.tools.ToolRisk
import java.time.LocalTime
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Job
import kotlinx.coroutines.async
import kotlinx.coroutines.awaitAll
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asSharedFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch

enum class HeadsDownTab(val label: String) {
    Overview("Overview"),
    Conversation("Conversation"),
    Routines("Routines"),
    History("History"),
    Settings("Settings"),
}

/** A pass's messages, read when the user opens it. */
sealed interface PassTranscript {
    data object Loading : PassTranscript

    data class Failed(val message: String) : PassTranscript

    data class Loaded(val messages: List<PassMessage>) : PassTranscript
}

/** What the Heads down page shows. A null list hasn't loaded yet; one that failed to reload stays up. */
data class HeadsDownPage(
    val tab: HeadsDownTab = HeadsDownTab.Overview,
    val status: HeadsDownStatus? = null,
    val questions: List<HeadsDownQuestion> = emptyList(),
    /** The tools the approvals are about, as their servers list them now. */
    val promptTools: Map<SeenTool, PromptTool> = emptyMap(),
    val streams: List<WorkStream>? = null,
    val passes: List<HeadsDownPass>? = null,
    val messages: List<HeadsDownMessage> = emptyList(),
    val autoApprovals: List<HeadsDownQuestion> = emptyList(),
    val reviewStream: ReviewStream? = null,
    val routines: HeadsDownRoutines? = null,
    val routinesError: String? = null,
    /** Loaded only while its tab is open: it holds the text of every pass in the run. */
    val conversation: HeadsDownConversation? = null,
    val conversationError: String? = null,
    val transcripts: Map<String, PassTranscript> = emptyMap(),
    /** Loaded once the user opens it. */
    val scorecard: Scorecard? = null,
    val scorecardError: String? = null,
    /** The user's workspaces, by lowercase id. */
    val workspaceNames: Map<String, String> = emptyMap(),
    val refreshing: Boolean = false,
    val loadError: String? = null,
    /** The controls with a request running, by [ActionKey]. */
    val busy: Set<String> = emptySet(),
    /** Why a control's last action failed. Kept until it is used again. */
    val actionErrors: Map<String, String> = emptyMap(),
    /** What the user has typed, by [ActionKey]. A stream's comment box is open while it has an entry. */
    val drafts: Map<String, String> = emptyMap(),
    /** The stop time picked for the next start. */
    val startStopTime: LocalTime? = null,
    /** The commit the user is being asked to mark safe to ship. */
    val headToMark: HeadToMark? = null,
    /** The Add routine form while it is open. */
    val routineForm: RoutineForm? = null,
) {
    /** The tools whose approvals can't offer to allow them. One that hasn't been read yet isn't here. */
    val alwaysAsking: Set<SeenTool>
        get() = promptTools.filter { (seen, prompt) -> prompt.loaded && alwaysAsks(seen, prompt.tool) }.keys
}

/** [stream]'s PR's head commit, read when the user asked to mark it safe to ship. */
data class HeadToMark(val stream: WorkStream, val ship: WorkStreamShip, val sha: String)

/** Names one control on the page, so its spinner, error and typed text stay its own. */
object ActionKey {
    const val RUN = "run"
    const val ALLOW_TOOL = "allow-tool"
    const val MESSAGE = "message"
    const val REPLY = "reply"
    const val ROUTINES = "routines"
    const val ROUTINE_FORM = "routine-form"

    fun question(id: String) = "question:$id"
    fun stream(id: String) = "stream:$id"
    fun comment(streamId: String) = "comment:$streamId"
    fun merge(itemId: String) = "merge:$itemId"
}

/**
 * The Heads down page: the run and its controls, what it waits on the user
 * for, its work streams, passes and routines. The page's stream says when to
 * read the lists again and carries the pass in flight.
 */
class HeadsDownViewModel(
    private val api: HeadsDownApi,
    private val tools: McpToolsApi,
    private val attention: AttentionRepository,
    /** True once the user taps Sign out. The page stays up until the server answers, but must not act. */
    private val signingOut: StateFlow<Boolean>,
    private val workspaces: suspend () -> List<WorkspaceSummary>,
) : ViewModel() {
    private val _state = MutableStateFlow(HeadsDownPage())
    val state: StateFlow<HeadsDownPage> = _state.asStateFlow()

    private val promptTools = PromptTools(tools, viewModelScope, mayAct = { !signingOut.value })

    private val _live = MutableStateFlow<LivePass?>(null)

    /** The pass in flight. Apart from [state], since it changes with every streamed token. */
    val live: StateFlow<LivePass?> = _live.asStateFlow()

    private val _openUrls = MutableSharedFlow<String>(extraBufferCapacity = 1)

    /** PRs to open in the browser. One that arrives while the page is off screen is dropped, not opened later. */
    val openUrls: SharedFlow<String> = _openUrls.asSharedFlow()

    /** The bell's items, which carry held merges and merge alerts. */
    val attentionState = attention.state

    private var loading: Job? = null
    private var loadAgain = false

    /** Questions answered here. A list read before the answer landed must not offer them again. */
    private val settled = mutableSetOf<String>()

    /** Counts the routine lists that came back from an action, so a read that began earlier doesn't replace one. */
    private var routinesVersion = 0

    init {
        viewModelScope.launch { promptTools.state.collect { tools -> _state.update { it.copy(promptTools = tools) } } }
    }

    /**
     * Follows the page's stream until cancelled, or until the sign-in ends. The
     * stream doesn't replay what it missed, so every connection starts by
     * reading the lists again.
     */
    suspend fun follow() {
        var wait = FIRST_RETRY_MS
        while (true) {
            // What was missed would leave a gap in the pass's text, so only what comes next is shown.
            _live.update { live -> live?.let { LivePass(it.passId) } }
            refresh()
            try {
                api.headsDownStream().collect { event ->
                    wait = FIRST_RETRY_MS
                    _live.update { followPass(it, event) }
                    if (changesLists(event)) refresh()
                }
            } catch (e: CancellationException) {
                throw e
            } catch (_: UnauthorizedException) {
                return
            } catch (_: Exception) {
                // Dropped. The reads on the next connection say so if the server can't be reached.
            }
            delay(wait)
            wait = (wait * 2).coerceAtMost(MAX_RETRY_MS)
        }
    }

    /** Reads the lists again. One read runs at a time, so an older answer can't land after a newer one. */
    fun refresh() {
        if (loading?.isActive == true) {
            loadAgain = true
            return
        }
        loading = viewModelScope.launch {
            do {
                loadAgain = false
                loadAll()
            } while (loadAgain)
        }
    }

    private suspend fun loadAll() = coroutineScope {
        val passAtStart = _live.value?.passId
        val routinesAtStart = routinesVersion
        _state.update { it.copy(refreshing = true) }

        launch { load(workspaces) { list -> copy(workspaceNames = list.associate { it.id.lowercase() to it.name }) } }
        launch { load(api::headsDownAutoApprovals) { copy(autoApprovals = it) } }
        launch { load(api::reviewStream) { copy(reviewStream = it) } }
        launch {
            val error = load(api::headsDownRoutines) { if (routinesVersion == routinesAtStart) copy(routines = it) else this }
            _state.update { it.copy(routinesError = error) }
        }
        if (_state.value.tab == HeadsDownTab.Conversation) launch { loadConversation() }

        val statusRead = async { load(api::headsDownStatus) { copy(status = it) } }
        val passesRead = async { load(api::headsDownPasses) { copy(passes = it) } }
        val errors = listOf(
            statusRead,
            passesRead,
            async {
                load(api::headsDownQuestions) { list -> copy(questions = list.filter { it.id !in settled }) }
                    .also { promptTools.show(_state.value.questions.mapNotNull(::ratedTool).toSet()) }
            },
            async { load(api::workStreams) { copy(streams = it) } },
            async { load(api::headsDownMessages) { copy(messages = it) } },
        ).awaitAll()
        _state.update { page ->
            page.copy(refreshing = false, loadError = errors.firstNotNullOfOrNull { it }?.let { "Couldn't load heads-down mode: $it" })
        }
        val page = _state.value
        val status = page.status.takeIf { statusRead.await() == null }
        val passes = page.passes.takeIf { passesRead.await() == null }
        // Only a pass that was live before the read: one that started since isn't in these lists yet.
        _live.update { if (it != null && it.passId == passAtStart && passIsOver(it.passId, status, passes)) null else it }
    }

    private suspend fun loadConversation() {
        val error = load(api::headsDownConversation) { if (tab == HeadsDownTab.Conversation) copy(conversation = it) else this }
        _state.update { it.copy(conversationError = error) }
    }

    /** Reads one list and applies it. Returns why it failed, leaving what was loaded, or null. */
    private suspend fun <T> load(read: suspend () -> T, apply: HeadsDownPage.(T) -> HeadsDownPage): String? = try {
        val value = read()
        _state.update { it.apply(value) }
        null
    } catch (e: CancellationException) {
        throw e
    } catch (e: Exception) {
        e.message ?: "no answer from the server"
    }

    fun selectTab(tab: HeadsDownTab) {
        if (tab == _state.value.tab) return
        // Dropped with its tab, so opening it later doesn't show an old copy.
        _state.update { it.copy(tab = tab, conversation = null, conversationError = null) }
        if (tab == HeadsDownTab.Conversation) refresh()
    }

    /** Reads a pass's messages each time it is opened, since a pass still running adds to them. */
    fun loadTranscript(passId: String) {
        val current = _state.value.transcripts[passId]
        if (current is PassTranscript.Loading) return
        fun show(transcript: PassTranscript) = _state.update { it.copy(transcripts = it.transcripts + (passId to transcript)) }
        if (current !is PassTranscript.Loaded) show(PassTranscript.Loading)
        viewModelScope.launch {
            try {
                show(PassTranscript.Loaded(api.headsDownPassMessages(passId)))
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                if (current !is PassTranscript.Loaded) show(PassTranscript.Failed(e.message ?: "Couldn't load it"))
            }
        }
    }

    /** Reads the weekly scorecard each time it is opened. */
    fun loadScorecard() {
        viewModelScope.launch {
            val error = load(api::headsDownScorecard) { copy(scorecard = it) }
            _state.update { it.copy(scorecardError = error?.let { why -> "Couldn't load the weekly scorecard: $why" }) }
        }
    }

    fun setDraft(key: String, text: String) = _state.update { it.copy(drafts = it.drafts + (key to text)) }

    /** Drops what was typed under [key], and its error. */
    fun dropDraft(key: String) = _state.update { it.copy(drafts = it.drafts - key, actionErrors = it.actionErrors - key) }

    fun clearError(key: String) = _state.update { it.copy(actionErrors = it.actionErrors - key) }

    // ---- the run ----

    fun setStartStopTime(time: LocalTime?) = _state.update { it.copy(startStopTime = time) }

    fun start() {
        val page = _state.value
        val focus = page.drafts[ActionKey.RUN].orEmpty()
        val stopTime = page.startStopTime
        act(ActionKey.RUN) {
            api.startHeadsDown(focus.trim(), stopTime?.let { nextOccurrence(it) })
            dropSentDraft(ActionKey.RUN, focus)
            _state.update { it.copy(startStopTime = null) }
        }
    }

    fun control(control: HeadsDownControl) = act(ActionKey.RUN) { api.controlHeadsDown(control) }

    /** Null clears the stop time. */
    fun setStopTime(time: LocalTime?) = act(ActionKey.RUN) { api.setHeadsDownStopAt(time?.let { nextOccurrence(it) }) }

    // ---- questions and merges ----

    /** Answers the question on the card the user tapped, whatever the list holds by now. */
    fun answer(question: HeadsDownQuestion, answer: HeadsDownAnswer) = act(ActionKey.question(question.id)) {
        api.answerHeadsDown(question.id, answer)
        settle(question)
    }

    /** Denies a held merge and opens its PR, as the button says. */
    fun denyMerge(question: HeadsDownQuestion, review: MergeReview, directions: String) {
        if (review.questionId != question.id) return
        act(ActionKey.question(question.id)) {
            api.answerHeadsDown(question.id, denial(directions))
            settle(question)
            review.reviewUrl?.let(_openUrls::tryEmit)
        }
    }

    /**
     * Approves this call, then lets heads-down mode make it unasked from now on.
     * In that order, so a refused answer allows nothing. Only the definition the
     * user was asked about is allowed. The card is gone by the second step, so
     * its failure shows over the page.
     */
    fun allowTool(question: HeadsDownQuestion, inChatToo: Boolean = false) {
        val tool = allowableTool(question) ?: return
        act(ActionKey.question(question.id)) {
            clearError(ActionKey.ALLOW_TOOL)
            api.answerHeadsDown(question.id, HeadsDownAnswer(choice = "approve"))
            settle(question)
            if (signingOut.value) return@act
            val why = try {
                if (tools.allowTool(tool, chat = inChatToo, headsDown = true)) return@act
                "it or its suggested risk changed after this prompt was shown, or the server removed it."
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                e.message ?: "no answer from the server"
            }
            val error = "The call was approved, but ${tool.id} still asks each time: $why"
            _state.update { it.copy(actionErrors = it.actionErrors + (ActionKey.ALLOW_TOOL to error)) }
        }
    }

    fun setToolRisk(question: HeadsDownQuestion, risk: ToolRisk) {
        ratedTool(question)?.let { promptTools.setRisk(it, risk) }
    }

    fun setToolTrust(question: HeadsDownQuestion, trusted: Boolean) {
        ratedTool(question)?.let { promptTools.setTrusted(it, trusted) }
    }

    fun dismiss(question: HeadsDownQuestion) = act(ActionKey.question(question.id)) {
        api.dismissHeadsDown(question.id)
        settle(question)
    }

    private fun settle(question: HeadsDownQuestion) {
        settled += question.id
        dropDraft(ActionKey.question(question.id))
        _state.update { page -> page.copy(questions = page.questions.filterNot { it.id == question.id }) }
        attention.state.value.items.filter { it.headsDownQuestionId == question.id }.forEach { attention.forgetItem(it.id) }
    }

    /** Clears a merge alert from the bell. The merge itself doesn't wait on it. */
    fun acknowledgeMerge(item: AttentionItem) = act(ActionKey.merge(item.id)) { attention.dismissItem(item.id) }

    // ---- work streams and messages ----

    fun setStreamPaused(stream: WorkStream, paused: Boolean) =
        act(ActionKey.stream(stream.id)) { api.setWorkStreamPaused(stream.id, paused) }

    /** [status] is "done" or "dropped". */
    fun setStreamStatus(stream: WorkStream, status: String) =
        act(ActionKey.stream(stream.id)) { api.setWorkStreamStatus(stream.id, status) }

    /** Reads the PR's head commit, then asks the user about that commit. */
    fun askToMarkSafe(stream: WorkStream) {
        val ship = stream.ship ?: return
        act(ActionKey.stream(stream.id)) {
            val sha = api.safeToShipHead(stream.id)
            _state.update { it.copy(headToMark = HeadToMark(stream, ship, sha)) }
        }
    }

    fun dropHeadToMark() = _state.update { it.copy(headToMark = null) }

    /** Marks the commit the user was shown. A refusal shows on the card, and the next press reads the head afresh. */
    fun markSafe(head: HeadToMark) {
        dropHeadToMark()
        act(ActionKey.stream(head.stream.id)) { api.markSafeToShip(head.stream.id, head.sha) }
    }

    fun unmarkSafe(stream: WorkStream) = act(ActionKey.stream(stream.id)) { api.unmarkSafeToShip(stream.id) }

    /** Sends what is typed under [key]: a message for the run, or a comment on [stream]. */
    fun send(key: String, stream: WorkStream? = null) {
        val draft = _state.value.drafts[key].orEmpty()
        if (draft.isBlank()) return
        act(key) {
            api.sendHeadsDownMessage(draft.trim(), stream?.id)
            dropSentDraft(key, draft)
        }
    }

    fun deleteComment(stream: WorkStream, comment: HeadsDownMessage) =
        act(ActionKey.comment(stream.id)) { api.deleteHeadsDownMessage(comment.id) }

    /** Leaves anything typed while the request ran. */
    private fun dropSentDraft(key: String, sent: String) =
        _state.update { if (it.drafts[key].orEmpty() == sent) it.copy(drafts = it.drafts - key) else it }

    // ---- routines ----

    fun toggleRoutine(routine: HeadsDownRoutine) =
        changeRoutines { api.setHeadsDownRoutineEnabled(routine.name, !routine.enabled) }

    fun deleteRoutine(routine: HeadsDownRoutine) = changeRoutines { api.deleteHeadsDownRoutine(routine.name) }

    fun reloadRoutines() = changeRoutines { api.reloadHeadsDownRoutines() }

    /** Null closes the form. */
    fun setRoutineForm(form: RoutineForm?) = _state.update {
        it.copy(routineForm = form, actionErrors = if (form == null) it.actionErrors - ActionKey.ROUTINE_FORM else it.actionErrors)
    }

    fun saveRoutine() {
        val form = _state.value.routineForm?.takeIf { it.ready } ?: return
        changeRoutines(ActionKey.ROUTINE_FORM) {
            api.createHeadsDownRoutine(form.toRoutine()).also {
                _state.update { if (it.routineForm == form) it.copy(routineForm = null) else it }
            }
        }
    }

    private fun changeRoutines(key: String = ActionKey.ROUTINES, change: suspend () -> HeadsDownRoutines) = act(key) {
        val routines = change()
        routinesVersion++
        _state.update { it.copy(routines = routines, routinesError = null) }
    }

    /**
     * Runs one action at a time per control, so a double tap can't act twice.
     * It does nothing once the user signs out.
     * The lists are read again either way: a refusal usually means they were out of date.
     */
    private fun act(key: String, action: suspend () -> Unit) {
        if (signingOut.value || key in _state.value.busy) return
        _state.update { it.copy(busy = it.busy + key, actionErrors = it.actionErrors - key) }
        viewModelScope.launch {
            try {
                action()
            } catch (e: CancellationException) {
                throw e
            } catch (_: ReauthCancelledException) {
                // The user closed the code prompt; nothing was sent.
            } catch (e: Exception) {
                _state.update { it.copy(actionErrors = it.actionErrors + (key to (e.message ?: "Couldn't send that"))) }
            } finally {
                _state.update { it.copy(busy = it.busy - key) }
            }
            refresh()
        }
    }

    private companion object {
        const val FIRST_RETRY_MS = 1_000L
        const val MAX_RETRY_MS = 30_000L
    }
}

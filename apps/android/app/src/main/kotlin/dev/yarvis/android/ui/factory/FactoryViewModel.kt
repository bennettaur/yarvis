package dev.yarvis.android.ui.factory

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dev.yarvis.android.api.FactoryApi
import dev.yarvis.android.api.FactoryConfig
import dev.yarvis.android.api.FactoryFeedSkip
import dev.yarvis.android.api.FactoryLine
import dev.yarvis.android.api.FactoryRequest
import dev.yarvis.android.api.FactoryRun
import dev.yarvis.android.api.FactorySettings
import dev.yarvis.android.api.FactoryTiming
import dev.yarvis.android.api.Repo
import dev.yarvis.android.api.ShapingApi
import dev.yarvis.android.api.ShapingRun
import dev.yarvis.android.api.WorkspacesApi
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asSharedFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.joinAll
import kotlinx.coroutines.launch

/** What the page loads on its own, so one part failing leaves the others up. */
enum class FactoryPart(val label: String) {
    Runs("runs"),
    Requests("requests"),
    Shaping("shaping runs"),
    Settings("the factory lines"),
    Repos("repos"),
    Config("the factory's settings"),
    FeedSkips("the feeders' skips"),
    Timing("stage times"),
}

data class FactoryState(
    /** Null until the first load answers. */
    val runs: List<FactoryRun>? = null,
    /** The open requests from every run, the one holding up the most first. */
    val requests: List<FactoryRequest> = emptyList(),
    /** Set while the user goes through [requests] one at a time. */
    val walk: RequestWalk? = null,
    val timing: FactoryTiming = FactoryTiming(),
    val shaping: List<ShapingRun> = emptyList(),
    val settings: FactorySettings? = null,
    val repos: List<Repo> = emptyList(),
    val config: FactoryConfig? = null,
    val skips: List<FactoryFeedSkip> = emptyList(),
    val refreshing: Boolean = false,
    val loadErrors: Map<FactoryPart, String> = emptyMap(),
    /** Why queueing, moving, answering, saving or starting to shape failed. It stays until the user dismisses it or acts again. */
    val actionError: String? = null,
    val form: QueueForm = QueueForm(),
    val shapingForm: ShapingForm = ShapingForm(),
    /** The time limit while the user edits it; null shows the saved one. */
    val timeLimitDraft: String? = null,
    val busy: Boolean = false,
) {
    val lines: List<FactoryLine> get() = settings?.factoryLines.orEmpty()

    /** The requests on screen: all of them, or the walk's one. */
    val shownRequests: List<FactoryRequest> get() = walk?.let { on -> requests.filter { it.id == on.current } } ?: requests

    /** Nothing to show yet, and no failure to show instead. */
    val loading: Boolean get() = runs == null && FactoryPart.Runs !in loadErrors

    /** One line per reason, since a server that is down fails every part the same way. */
    val loadErrorLines: List<String>
        get() = loadErrors.entries.groupBy({ it.value }, { it.key.label }).map { (why, parts) ->
            "Couldn't load ${parts.joinToString(", ")}: $why"
        }
}

/** The Factory page: the queue form, the requests waiting on the user, the board and the shaping runs. */
class FactoryViewModel(
    private val api: FactoryApi,
    private val shaping: ShapingApi,
    private val workspaces: WorkspacesApi,
    private val writes: CoroutineScope,
) : ViewModel() {
    private val _state = MutableStateFlow(FactoryState())
    val state: StateFlow<FactoryState> = _state.asStateFlow()

    private val _startedShaping = MutableSharedFlow<String>(extraBufferCapacity = 1)

    /** Shaping runs to open once they have started. One that starts while the page is off screen is only listed, not opened later. */
    val startedShaping: SharedFlow<String> = _startedShaping.asSharedFlow()

    val answerer = RequestAnswerer(
        api,
        repos = workspaces::repos,
        scope = writes,
        reload = ::reloadBoard,
        notify = { message -> _state.update { it.copy(actionError = message) } },
    )

    private var poll: Job? = null

    /** What runs change. Re-read on a timer. */
    private var board: Job? = null

    /** What rarely changes, and the feeders' skips. Read when the page opens and on a pull to refresh. */
    private var setup: Job? = null

    /** Hides the refresh indicator once both loads end. */
    private var refreshEnd: Job? = null

    /** Counts config saves starting and ending, so a load that overlapped one is dropped. */
    private var configSaves = 0

    fun resume() {
        poll?.cancel()
        poll = viewModelScope.launch {
            refresh()
            while (true) {
                delay(POLL_MS)
                // A slow answer is waited for rather than cancelled by the next one.
                board?.join()
                reloadBoard()
            }
        }
    }

    fun pause() {
        poll?.cancel()
        poll = null
    }

    fun refresh() {
        _state.update { it.copy(refreshing = true) }
        reloadBoard()
        loadSetup()
        val loads = listOfNotNull(board, setup)
        refreshEnd?.cancel()
        refreshEnd = viewModelScope.launch {
            loads.joinAll()
            _state.update { it.copy(refreshing = false) }
        }
    }

    /** A newer load replaces one still running, so an older answer can't land last. */
    private fun reloadBoard() {
        board?.cancel()
        board = viewModelScope.launch {
            // The server reads live and finished runs apart, so one that ends in between comes twice, and
            // a list with the same key twice crashes. The later copy is the finished one.
            launch { load(FactoryPart.Runs, api::factoryRuns) { state, runs -> state.copy(runs = runs.associateBy { it.id }.values.toList()) } }
            launch { load(FactoryPart.Requests, api::factoryRequests) { state, requests -> state.copy(requests = requests, walk = state.walk?.after(requests)) } }
            launch { load(FactoryPart.Timing, api::factoryTiming) { state, timing -> state.copy(timing = timing) } }
            launch { load(FactoryPart.Shaping, shaping::shapingRuns) { state, runs -> state.copy(shaping = runs) } }
        }
    }

    private fun loadSetup() {
        setup?.cancel()
        setup = viewModelScope.launch {
            launch { load(FactoryPart.Repos, workspaces::repos) { state, repos -> state.copy(repos = repos) } }
            launch {
                val saves = configSaves
                load(FactoryPart.Config, api::factoryConfig) { state, config ->
                    if (saves == configSaves) state.copy(config = config) else state
                }
            }
            launch {
                load(FactoryPart.Settings, api::factorySettings) { state, settings -> state.copy(settings = settings) }
                if (_state.value.lines.any { it.feeder != null }) {
                    load(FactoryPart.FeedSkips, api::factoryFeedSkips) { state, skips -> state.copy(skips = skips) }
                } else {
                    _state.update { it.copy(skips = emptyList(), loadErrors = it.loadErrors - FactoryPart.FeedSkips) }
                }
            }
        }
    }

    private suspend fun <T> load(part: FactoryPart, read: suspend () -> T, apply: (FactoryState, T) -> FactoryState) {
        try {
            val loaded = read()
            _state.update { apply(it, loaded).copy(loadErrors = it.loadErrors - part) }
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            _state.update { it.copy(loadErrors = it.loadErrors + (part to e.message.orEmpty())) }
        }
    }

    fun startWalk() = _state.update { it.copy(walk = walkThrough(it.requests)) }

    fun skipRequest() = _state.update { it.copy(walk = it.walk?.skip(it.requests)) }

    fun endWalk() = _state.update { it.copy(walk = null) }

    fun editForm(edit: (QueueForm) -> QueueForm) = _state.update { it.copy(form = edit(it.form)) }

    fun queue() {
        val current = _state.value
        val new = current.form.toSend(current.lines, current.repos) ?: return
        act("Couldn't queue the ticket") {
            api.enqueueFactoryRun(new)
            // Leaves anything typed while the request ran.
            _state.update { if (it.form == current.form) it.copy(form = it.form.cleared()) else it }
            reloadBoard()
        }
    }

    fun editShapingForm(edit: (ShapingForm) -> ShapingForm) = _state.update { it.copy(shapingForm = edit(it.shapingForm)) }

    fun startShaping() {
        val form = _state.value.shapingForm
        val new = form.toSend() ?: return
        act("Couldn't start shaping") {
            val run = shaping.startShapingRun(new)
            _state.update { if (it.shapingForm == form) it.copy(shapingForm = ShapingForm(form.kind)) else it }
            _startedShaping.tryEmit(run.id)
        }
    }

    fun move(run: FactoryRun, up: Boolean) = act("Couldn't move the run") {
        api.moveFactoryRun(run.id, up)
        reloadBoard()
    }

    fun togglePaused() {
        val paused = _state.value.config?.paused ?: return
        saveConfig(if (paused) "Couldn't resume the factory" else "Couldn't pause the factory") { it.copy(paused = !paused) }
    }

    fun editTimeLimit(text: String) = _state.update { it.copy(timeLimitDraft = text.filter { c -> c in '0'..'9' }) }

    /** Saves the edited time limit. One the server wouldn't take goes back to the saved one. */
    fun saveTimeLimit() {
        val current = _state.value
        val draft = current.timeLimitDraft ?: return
        val minutes = parseTimeLimit(draft)
        if (minutes == null || minutes == current.config?.buildTimeoutMinutes) {
            _state.update { it.copy(timeLimitDraft = null) }
            return
        }
        saveConfig("Couldn't save the time limit") { it.copy(buildTimeoutMinutes = minutes) }
    }

    fun dismissActionError() = _state.update { it.copy(actionError = null) }

    /** Saves whole, so it changes what is stored now rather than what the page last read. */
    private fun saveConfig(failure: String, change: (FactoryConfig) -> FactoryConfig) = act(failure) {
        configSaves++
        try {
            val saved = api.saveFactoryConfig(change(api.factoryConfig()))
            _state.update {
                val draft = it.timeLimitDraft.takeUnless { text -> text == saved.buildTimeoutMinutes.toString() }
                it.copy(config = saved, timeLimitDraft = draft, loadErrors = it.loadErrors - FactoryPart.Config)
            }
        } finally {
            configSaves++
        }
    }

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
        /** Builds finish on the server's minute tick, so the board re-reads on its own. */
        const val POLL_MS = 10_000L
    }
}

package dev.yarvis.android.ui.automations

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dev.yarvis.android.api.AutomationsApi
import dev.yarvis.android.api.BuiltInJob
import dev.yarvis.android.api.ChatTask
import dev.yarvis.android.api.HeadsDownApi
import dev.yarvis.android.api.HeadsDownRoutines
import dev.yarvis.android.api.HeadsDownStatus
import dev.yarvis.android.api.ReauthCancelledException
import dev.yarvis.android.api.ScheduledJob
import dev.yarvis.android.api.ScheduledJobInput
import dev.yarvis.android.api.ScheduledJobRun
import dev.yarvis.android.api.ScheduledJobStatus
import dev.yarvis.android.api.Specialist
import dev.yarvis.android.api.WorkStream
import dev.yarvis.android.api.WorkspaceSummary
import java.time.Instant
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeoutOrNull

/** What the page reads, each on its own, so one that fails says so beside the rest. */
enum class AutomationList(val what: String) {
    Jobs("scheduled jobs"),
    Routines("routines"),
    Watches("watches"),
    Tasks("chat tasks"),
    HeadsDown("when heads down runs next"),
    BuiltIn("the built-in jobs"),
}

/** What is open over the list. */
sealed interface Pane {
    /** A routine, watch or chat task, by its row's key. */
    data class Details(val key: String) : Pane

    /** A blank form of each kind, so changing the kind loses nothing. */
    data class New(
        val kind: NewKind = NewKind.Job,
        val job: ScheduledJobInput = EMPTY_JOB,
        val routine: RoutineForm = RoutineForm(),
        val watch: WatchForm = WatchForm(),
    ) : Pane

    data class Job(
        val id: String,
        val draft: ScheduledJobInput,
        val saved: ScheduledJobInput,
        /** Null until they load. */
        val runs: List<ScheduledJobRun>? = null,
        val runsError: String? = null,
        val notice: String? = null,
    ) : Pane
}

/** Whether closing [this] would lose something the user typed. */
val Pane.edited: Boolean
    get() = when (this) {
        is Pane.Details -> false
        is Pane.New -> copy(kind = NewKind.Job) != Pane.New()
        is Pane.Job -> draft != saved
    }

/** What the Automations page shows. A null list hasn't loaded yet; one that failed to reload stays up. */
data class AutomationsPage(
    val jobs: List<ScheduledJobStatus>? = null,
    val routines: HeadsDownRoutines? = null,
    val streams: List<WorkStream>? = null,
    val tasks: List<ChatTask>? = null,
    val headsDown: HeadsDownStatus? = null,
    val builtIn: List<BuiltInJob>? = null,
    val specialists: List<Specialist> = emptyList(),
    /** The user's workspaces, by lowercase id. */
    val workspaceNames: Map<String, String> = emptyMap(),
    /** Why each list that failed to load did. */
    val loadErrors: Map<AutomationList, String> = emptyMap(),
    val refreshing: Boolean = false,
    /** Jobs whose Run now is waiting for its run to end. */
    val startedHere: Set<String> = emptySet(),
    /** The rows and buttons with a request running. */
    val busy: Set<String> = emptySet(),
    /** Why the last change to the list failed. */
    val error: String? = null,
    val builtInOutcome: String? = null,
    val query: String = "",
    val pane: Pane? = null,
    val saving: Boolean = false,
    val paneError: String? = null,
    /** The user is being asked whether to drop what they typed. */
    val confirmingDiscard: Boolean = false,
    /** When the lists were last read. Times such as "2 hours ago" are worked out again on each read. */
    val readAt: Instant? = null,
    /** The row the user is being asked about before it is deleted, dropped or cancelled. */
    val confirmingCancel: AutomationRow? = null,
) {
    /** Whether [list] has loaded or failed to, so the page isn't still waiting for it. */
    fun answered(list: AutomationList): Boolean = list in loadErrors || when (list) {
        AutomationList.Jobs -> jobs
        AutomationList.Routines -> routines
        AutomationList.Watches -> streams
        AutomationList.Tasks -> tasks
        AutomationList.HeadsDown -> headsDown
        AutomationList.BuiltIn -> builtIn
    } != null

    fun isRunning(job: ScheduledJobStatus): Boolean = job.running || job.job.id in startedHere

    /** Run now answers only once the run ends, so there is no use in starting a second one. */
    fun canRun(id: String): Boolean = jobs?.find { it.job.id == id }?.let { !isRunning(it) } == true
}

/**
 * The Automations page: everything that runs without the user, and the forms
 * that add to it. Every change is followed by reading the lists again, and its
 * row stays busy until they are in, so a second tap never acts on an old answer.
 */
class AutomationsViewModel(
    private val api: AutomationsApi,
    private val headsDown: HeadsDownApi,
    private val writes: CoroutineScope,
    private val workspaces: suspend () -> List<WorkspaceSummary>,
) : ViewModel() {
    private val _state = MutableStateFlow(AutomationsPage())
    val state: StateFlow<AutomationsPage> = _state.asStateFlow()

    private var reading: Job? = null
    private var readAgain = false

    /** Counts what has been open, so an answer that comes after the user moved on leaves the next form alone. */
    private var paneCount = 0

    /** Keeps the lists fresh while the page is on screen. Nothing tells the app when a run or a pass ends. */
    suspend fun follow() {
        while (true) {
            refresh().join()
            withTimeoutOrNull(POLL_MS) {
                while (true) {
                    delay(RUNNING_POLL_MS)
                    // Only the jobs can say that a run has ended.
                    if (_state.value.jobs.orEmpty().any { it.running } && reading?.isActive != true) read(::loadJobs).join()
                }
            }
        }
    }

    /** One read at a time. A request made during one reads again after it, and the job returned covers both. */
    fun refresh(): Job {
        reading?.takeIf { it.isActive }?.let {
            readAgain = true
            return it
        }
        return read(::loadAll)
    }

    private fun read(first: suspend () -> Unit): Job {
        readAgain = false
        return viewModelScope.launch {
            first()
            while (readAgain) {
                readAgain = false
                loadAll()
            }
        }.also { reading = it }
    }

    /** The user pulled the list down, which is the only read that shows a spinner. */
    fun pullToRefresh() {
        _state.update { it.copy(refreshing = true) }
        viewModelScope.launch {
            refresh().join()
            _state.update { it.copy(refreshing = false) }
        }
    }

    private suspend fun loadAll() {
        loadLists()
        _state.update { it.copy(readAt = Instant.now()) }
    }

    private suspend fun loadLists() = coroutineScope {
        launch { loadJobs() }
        launch { load(AutomationList.Routines, headsDown::headsDownRoutines) { list -> _state.update { it.copy(routines = list) } } }
        launch { load(AutomationList.Watches, headsDown::workStreams) { list -> _state.update { it.copy(streams = list) } } }
        launch { load(AutomationList.Tasks, api::chatTasks) { list -> _state.update { it.copy(tasks = list) } } }
        launch { load(AutomationList.HeadsDown, headsDown::headsDownStatus) { status -> _state.update { it.copy(headsDown = status) } } }
        launch { load(AutomationList.BuiltIn, api::builtInJobs) { list -> _state.update { it.copy(builtIn = list) } } }
        launch {
            // Only names what a watch found, so a failure isn't worth a line of its own.
            attempt { workspaces() }.onSuccess { list ->
                _state.update { page -> page.copy(workspaceNames = list.associate { it.id.lowercase() to it.name }) }
            }
        }
    }

    private suspend fun loadJobs() = load(AutomationList.Jobs, api::scheduledJobs, ::showJobs)

    private suspend fun <T> load(list: AutomationList, read: suspend () -> T, show: (T) -> Unit) {
        attempt(read).onSuccess { value ->
            show(value)
            _state.update { it.copy(loadErrors = it.loadErrors - list) }
        }.onFailure { e ->
            _state.update { it.copy(loadErrors = it.loadErrors + (list to messageOf(e))) }
        }
    }

    private fun showJobs(jobs: List<ScheduledJobStatus>) {
        val before = _state.value
        _state.update { it.copy(jobs = jobs) }
        val open = (before.pane as? Pane.Job)?.id ?: return
        val lastRun = { list: List<ScheduledJobStatus>? -> list?.find { it.job.id == open }?.lastRun }
        if (lastRun(before.jobs) != lastRun(jobs)) loadRuns(open)
    }

    fun setQuery(query: String) = _state.update { it.copy(query = query) }

    fun clearError() = _state.update { it.copy(error = null) }

    // ---- rows ----

    fun toggle(row: AutomationRow) = change(row.key) {
        when (val source = row.source) {
            is AutomationSource.Job -> {
                api.setScheduledJobEnabled(source.status.job.id, !row.on)
                // The list may fail to load next, and a job opened from it is saved with its switch.
                updateListed(source.status.job.id) { it.copy(enabled = !row.on) }
            }
            is AutomationSource.Routine -> headsDown.setHeadsDownRoutineEnabled(source.routine.name, !row.on)
            is AutomationSource.Watch -> headsDown.setWorkStreamPaused(source.stream.id, row.on)
            // A chat task can only be cancelled.
            is AutomationSource.Task -> Unit
        }
    }

    fun askToCancel(row: AutomationRow) = _state.update { it.copy(confirmingCancel = row) }

    fun keepRow() = _state.update { it.copy(confirmingCancel = null) }

    /** Deletes, drops or cancels the row the user was asked about. */
    fun confirmCancel() {
        val row = _state.value.confirmingCancel ?: return
        keepRow()
        val open = paneCount
        change(row.key) {
            when (val source = row.source) {
                is AutomationSource.Job -> api.deleteScheduledJob(source.status.job.id)
                is AutomationSource.Routine -> headsDown.deleteHeadsDownRoutine(source.routine.name)
                is AutomationSource.Watch -> headsDown.setWorkStreamStatus(source.stream.id, "dropped")
                is AutomationSource.Task -> api.cancelChatTask(source.task.id)
            }
            val shown = when (val pane = _state.value.pane) {
                is Pane.Details -> pane.key
                is Pane.Job -> jobKey(pane.id)
                else -> null
            }
            if (open == paneCount && shown == row.key) close()
        }
    }

    /** The user has their answer, so the watch is over. */
    fun finishWatch(stream: WorkStream) {
        val open = paneCount
        change("watch:${stream.id}") {
            headsDown.setWorkStreamStatus(stream.id, "done")
            if (open == paneCount) close()
        }
    }

    fun reloadRoutineFiles() = change(ROUTINE_FILES) { headsDown.reloadHeadsDownRoutines() }

    fun runBuiltIn(job: BuiltInJob) = change(builtInKey(job.name)) {
        _state.update { it.copy(builtInOutcome = null) }
        val outcome = api.runBuiltInJob(job.name)
        _state.update { it.copy(builtInOutcome = "${job.name}: ${listOfNotNull(outcome.status, outcome.detail).joinToString(", ")}") }
    }

    /** Runs one change at a time per [key], and holds the key until the lists show it. */
    private fun change(key: String, action: suspend () -> Unit) {
        if (key in _state.value.busy) return
        _state.update { it.copy(busy = it.busy + key, error = null) }
        writes.launch {
            try {
                attempt(action).onFailure(::showError)
                refresh().join()
            } finally {
                _state.update { it.copy(busy = it.busy - key) }
            }
        }
    }

    // ---- what is open over the list ----

    fun open(row: AutomationRow) {
        val source = row.source
        if (source !is AutomationSource.Job) return show(Pane.Details(row.key))
        // Its form would hold the old switch, and saving that would undo the change.
        if (row.key in _state.value.busy) return
        val job = source.status.job
        val input = jobInputFrom(job)
        show(Pane.Job(job.id, draft = input, saved = input))
        loadRuns(job.id)
        loadSpecialists()
    }

    fun openNew() {
        show(Pane.New())
        loadSpecialists()
    }

    fun edit(pane: Pane) = _state.update { if (it.saving) it else it.copy(pane = pane) }

    /** Closes the form, first asking whether to drop what was typed. */
    fun requestClose() {
        if (_state.value.pane?.edited == true) _state.update { it.copy(confirmingDiscard = true) } else close()
    }

    fun keepEditing() = _state.update { it.copy(confirmingDiscard = false) }

    fun close() = show(null)

    private fun show(pane: Pane?) {
        paneCount++
        _state.update { it.copy(pane = pane, saving = false, paneError = null, confirmingDiscard = false) }
    }

    private fun loadSpecialists() {
        viewModelScope.launch {
            // Without them the job can still go to the default agent.
            attempt(api::jobSpecialists).onSuccess { list -> _state.update { it.copy(specialists = list) } }
        }
    }

    fun save() {
        val page = _state.value
        if (page.saving) return
        when (val pane = page.pane) {
            is Pane.Job -> if (canSaveJob(pane.draft) && jobKey(pane.id) !in page.busy) saveJob(jobKey(pane.id)) { api.updateScheduledJob(pane.id, pane.draft) }
            is Pane.New -> when (pane.kind) {
                NewKind.Job -> if (canSaveJob(pane.job)) saveJob { api.createScheduledJob(pane.job) }
                NewKind.Routine -> if (pane.routine.ready) saveForm { headsDown.createHeadsDownRoutine(pane.routine.toRoutine()) }
                NewKind.Watch -> if (pane.watch.ready) saveForm { api.createWatch(pane.watch.title.trim(), pane.watch.condition.trim()) }
            }
            is Pane.Details, null -> Unit
        }
    }

    private fun saveForm(write: suspend () -> Unit) = send(write) { close() }

    /** The job stays open once saved, with its history below. */
    private fun saveJob(row: String? = null, write: suspend () -> ScheduledJob) = send({ write().also(::listSaved) }, row) { job ->
        val input = jobInputFrom(job)
        _state.update {
            val runs = (it.pane as? Pane.Job)?.runs
            it.copy(pane = Pane.Job(job.id, draft = input, saved = input, runs = runs), saving = false)
        }
        loadRuns(job.id)
    }

    /**
     * Sends the open form. Once the user has closed it, a failure shows with the list instead.
     * [row] stays busy until the lists are in, so a job can't be opened again, or switched, from its old copy.
     */
    private fun <T> send(write: suspend () -> T, row: String? = null, onSaved: (T) -> Unit) {
        val open = paneCount
        _state.update { it.copy(saving = true, paneError = null, busy = it.busy + setOfNotNull(row)) }
        writes.launch {
            try {
                attempt(write).onSuccess { saved ->
                    if (open == paneCount) onSaved(saved)
                    refresh().join()
                }.onFailure { e ->
                    if (open != paneCount) return@onFailure showError(e)
                    _state.update { it.copy(saving = false, paneError = messageOf(e).takeUnless { _ -> e is ReauthCancelledException }) }
                }
            } finally {
                _state.update { it.copy(busy = it.busy - setOfNotNull(row)) }
            }
        }
    }

    /** The list may fail to load next, and the job may be opened from it. */
    private fun listSaved(job: ScheduledJob) = updateListed(job.id) { job }

    private fun updateListed(id: String, change: (ScheduledJob) -> ScheduledJob) =
        _state.update { page -> page.copy(jobs = page.jobs?.map { if (it.job.id == id) it.copy(job = change(it.job)) else it }) }

    // ---- a job's runs ----

    private fun loadRuns(id: String) {
        viewModelScope.launch {
            attempt { api.scheduledJobRuns(id) }
                .onSuccess { runs -> updateJob(id) { it.copy(runs = runs, runsError = null) } }
                .onFailure { e -> updateJob(id) { it.copy(runsError = messageOf(e)) } }
        }
    }

    private fun updateJob(id: String, change: (Pane.Job) -> Pane.Job) = _state.update { page ->
        val pane = page.pane as? Pane.Job
        if (pane?.id == id) page.copy(pane = change(pane)) else page
    }

    fun runNow(id: String) {
        if (!_state.value.canRun(id)) return
        _state.update { it.copy(startedHere = it.startedHere + id) }
        updateJob(id) { it.copy(notice = "Running…") }
        writes.launch {
            try {
                attempt { api.runScheduledJob(id) }
                    .onSuccess { outcome -> updateJob(id) { it.copy(notice = runNotice(outcome)) } }
                    .onFailure { e ->
                        if ((_state.value.pane as? Pane.Job)?.id == id) updateJob(id) { it.copy(notice = messageOf(e)) } else showError(e)
                    }
                refresh().join()
            } finally {
                _state.update { it.copy(startedHere = it.startedHere - id) }
            }
        }
    }

    // ---- failures ----

    private fun showError(e: Throwable) {
        // The user closed the code prompt; nothing was sent.
        if (e !is ReauthCancelledException) _state.update { it.copy(error = messageOf(e)) }
    }

    private fun messageOf(e: Throwable) = e.message ?: "no answer from the server"

    private suspend fun <T> attempt(block: suspend () -> T): Result<T> = try {
        Result.success(block())
    } catch (e: CancellationException) {
        throw e
    } catch (e: Exception) {
        Result.failure(e)
    }

    companion object {
        /** The busy key of Reload files. */
        const val ROUTINE_FILES = "routine-files"
        private const val RUNNING_POLL_MS = 5_000L
        private const val POLL_MS = 30_000L

        fun builtInKey(name: String) = "built-in:$name"
    }
}

package dev.yarvis.android.ui.workspaces

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dev.yarvis.android.api.AgentConfig
import dev.yarvis.android.api.NewWorkspace
import dev.yarvis.android.api.Repo
import dev.yarvis.android.api.WorkspaceSummary
import dev.yarvis.android.api.WorkspaceTask
import dev.yarvis.android.api.WorkspacesApi
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch

/** A ticked repo's remote branches, fetched when it is ticked. */
sealed interface Branches {
    data object Loading : Branches
    data class Loaded(val names: List<String>) : Branches
    data class Failed(val message: String) : Branches
}

data class NewWorkspaceState(
    val name: String = "",
    val repos: List<Repo> = emptyList(),
    val reposLoading: Boolean = true,
    val reposError: String? = null,
    val tasks: List<WorkspaceTask> = emptyList(),
    val ticked: Set<String> = emptySet(),
    val branches: Map<String, Branches> = emptyMap(),
    /** The existing branch picked or typed per repo id; blank or absent is a new branch. */
    val chosenBranch: Map<String, String> = emptyMap(),
    val taskId: String? = null,
    /** The configured harnesses, for the picker. Empty when the config can't be
     * read, which hides the picker and lets the default run. */
    val agentConfig: AgentConfig = AgentConfig(),
    /** The harness the picker settled on; null is the user's default. */
    val pickedHarness: String? = null,
    val busy: Boolean = false,
    val error: String? = null,
    /** Set once the workspace exists; the screen moves to its detail. */
    val created: WorkspaceSummary? = null,
)

/** The new-workspace form, with the web's and the Mac app's labels and validation. */
class NewWorkspaceViewModel(
    private val api: WorkspacesApi,
    private val writes: CoroutineScope,
    name: String = "",
    /** The task the form opened from. */
    task: WorkspaceTask? = null,
    private val startWork: Boolean = false,
) : ViewModel() {
    private val _state = MutableStateFlow(NewWorkspaceState(name = name, tasks = listOfNotNull(task), taskId = task?.id))
    val state: StateFlow<NewWorkspaceState> = _state.asStateFlow()

    init {
        viewModelScope.launch {
            try {
                val repos = api.repos()
                _state.update { it.copy(repos = repos, reposLoading = false) }
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                _state.update { it.copy(reposLoading = false, reposError = "Couldn't load repos: ${e.message}") }
            }
        }
        viewModelScope.launch {
            // Linking a task is optional, so a failure says nothing. The task the form
            // opened from stays in the picker, so its link can be seen and removed.
            val open = try {
                api.openTasks()
            } catch (e: CancellationException) {
                throw e
            } catch (_: Exception) {
                emptyList()
            }
            val missing = task?.takeIf { linked -> open.none { it.id == linked.id } }
            _state.update { it.copy(tasks = listOfNotNull(missing) + open) }
        }
        viewModelScope.launch {
            // The agent picker is a choice, not a requirement: a config that
            // can't be read leaves it hidden and the default runs.
            val config = try {
                api.agentConfig()
            } catch (e: CancellationException) {
                throw e
            } catch (_: Exception) {
                AgentConfig()
            }
            _state.update { it.copy(agentConfig = config) }
        }
    }

    fun pickHarness(id: String) {
        _state.update { it.copy(pickedHarness = id) }
    }

    fun setName(name: String) {
        _state.update { it.copy(name = name) }
    }

    fun setTask(taskId: String?) {
        _state.update { it.copy(taskId = taskId) }
    }

    fun toggle(repoId: String) {
        val wasTicked = repoId in _state.value.ticked
        _state.update { it.copy(ticked = if (wasTicked) it.ticked - repoId else it.ticked + repoId) }
        if (!wasTicked) {
            when (_state.value.branches[repoId]) {
                null, is Branches.Failed -> loadBranches(repoId)
                Branches.Loading, is Branches.Loaded -> Unit
            }
        }
    }

    fun loadBranches(repoId: String) {
        _state.update { it.copy(branches = it.branches + (repoId to Branches.Loading)) }
        viewModelScope.launch {
            val result = try {
                Branches.Loaded(api.repoBranches(repoId))
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                Branches.Failed(e.message ?: "Couldn't load branches")
            }
            _state.update { it.copy(branches = it.branches + (repoId to result)) }
        }
    }

    /** A blank [branch] asks for a new branch. */
    fun chooseBranch(repoId: String, branch: String) {
        _state.update { it.copy(chosenBranch = it.chosenBranch + (repoId to branch)) }
    }

    fun create() {
        val current = _state.value
        if (current.busy || current.created != null) return
        val name = current.name.trim()
        if (name.isEmpty()) {
            _state.update { it.copy(error = "Pick a name.") }
            return
        }
        // In the list's order, so the workspace's repos read as the form did.
        val repoIds = current.repos.map { it.id }.filter { it in current.ticked }
        val branches = current.chosenBranch
            .filterKeys { it in current.ticked }
            .mapValues { it.value.trim() }
            .filterValues { it.isNotEmpty() }
        val request = NewWorkspace(
            name = name,
            repoIds = repoIds,
            existingBranches = branches.ifEmpty { null },
            taskId = current.taskId,
            startWork = if (startWork) true else null,
            harness = current.pickedHarness,
        )
        _state.update { it.copy(busy = true, error = null) }
        writes.launch {
            try {
                val created = api.createWorkspace(request)
                _state.update { it.copy(busy = false, created = created) }
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                _state.update { it.copy(busy = false, error = e.message ?: "Couldn't create the workspace") }
            }
        }
    }
}

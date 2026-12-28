package dev.yarvis.android.ui.tasks

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dev.yarvis.android.api.NewTask
import dev.yarvis.android.api.TaskScope
import dev.yarvis.android.api.TasksApi
import dev.yarvis.android.api.UserTask
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.async
import kotlinx.coroutines.awaitAll
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch

data class TasksState(
    val filter: OwnerFilter = OwnerFilter.Mine,
    /** The open tasks. Null until the filter's first load answers. */
    val open: List<UserTask>? = null,
    /** Newest finished first. */
    val done: List<UserTask> = emptyList(),
    val refreshing: Boolean = false,
    val loadError: String? = null,
    /** Why an add, complete, reopen or delete failed. It stays until the user dismisses it or acts again. */
    val actionError: String? = null,
    val newTitle: String = "",
    val newScope: TaskScope = TaskScope.Daily,
    val adding: Boolean = false,
    /** Ids of the tasks being completed, reopened or deleted. */
    val changing: Set<String> = emptySet(),
    /** A task waiting on the user to confirm its delete. */
    val pendingDelete: UserTask? = null,
) {
    /** Nothing to show yet, and no failure to show instead. */
    val loading: Boolean get() = open == null && loadError == null
}

/** The Tasks page: open and recently finished tasks, whose to show, and the add form. */
class TasksViewModel(
    private val api: TasksApi,
    private val writes: CoroutineScope,
    private val today: () -> String = { taskToday() },
) : ViewModel() {
    private val _state = MutableStateFlow(TasksState())
    val state: StateFlow<TasksState> = _state.asStateFlow()

    private var load: Job? = null

    /** A newer refresh replaces one still running, so an older answer can't land last. What was loaded stays up. */
    fun refresh() {
        load?.cancel()
        _state.update { it.copy(refreshing = true) }
        load = viewModelScope.launch {
            try {
                val owners = _state.value.filter.owners
                val (open, done) = coroutineScope {
                    val open = owners.map { async { api.openUserTasks(it) } }
                    val done = owners.map { async { api.doneUserTasks(it, DONE_LIMIT) } }
                    open.awaitAll().flatten() to done.awaitAll().flatten()
                }
                _state.update {
                    it.copy(open = open, done = done.sortedByDescending { task -> task.completedAt.orEmpty() }, refreshing = false, loadError = null)
                }
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                _state.update { it.copy(refreshing = false, loadError = "Couldn't load tasks: ${e.message}") }
            }
        }
    }

    fun setFilter(filter: OwnerFilter) {
        if (filter == _state.value.filter) return
        // The other owner's tasks don't belong under this filter.
        _state.update { it.copy(filter = filter, open = null, done = emptyList(), loadError = null) }
        refresh()
    }

    fun setNewTitle(title: String) = _state.update { it.copy(newTitle = title) }

    fun setNewScope(scope: TaskScope) = _state.update { it.copy(newScope = scope) }

    fun add() {
        val current = _state.value
        val title = current.newTitle.trim()
        if (title.isEmpty() || current.adding) return
        val new = NewTask(title, current.newScope, if (current.newScope == TaskScope.Daily) today() else null)
        _state.update { it.copy(adding = true) }
        writes.launch {
            try {
                act("Couldn't add the task") {
                    api.createTask(new)
                    // Leaves anything typed while the request ran.
                    _state.update { if (it.newTitle == current.newTitle) it.copy(newTitle = "") else it }
                }
            } finally {
                _state.update { it.copy(adding = false) }
            }
        }
    }

    fun toggleDone(task: UserTask) {
        if (task.isDone) {
            change(task, "Couldn't reopen the task") { api.reopenTask(task.id) }
        } else {
            change(task, "Couldn't complete the task") { api.completeTask(task.id) }
        }
    }

    fun askToDelete(task: UserTask) {
        if (asksBeforeDelete(task)) _state.update { it.copy(pendingDelete = task) } else delete(task)
    }

    fun dismissActionError() = _state.update { it.copy(actionError = null) }

    fun cancelDelete() = _state.update { it.copy(pendingDelete = null) }

    fun confirmDelete() {
        val task = _state.value.pendingDelete ?: return
        cancelDelete()
        delete(task)
    }

    private fun delete(task: UserTask) = change(task, "Couldn't delete the task") { api.deleteTask(task.id) }

    /** Runs one change to a task at a time, so a double tap can't complete or delete it twice. */
    private fun change(task: UserTask, failure: String, action: suspend () -> Unit) {
        if (task.id in _state.value.changing) return
        _state.update { it.copy(changing = it.changing + task.id) }
        writes.launch {
            try {
                act(failure) {
                    action()
                    // The reload puts it back where it belongs. If that fails, a stale row can't be tapped again.
                    _state.update { state ->
                        state.copy(open = state.open?.filter { it.id != task.id }, done = state.done.filter { it.id != task.id })
                    }
                }
            } finally {
                _state.update { it.copy(changing = it.changing - task.id) }
            }
        }
    }

    private suspend fun act(failure: String, action: suspend () -> Unit) {
        // Cleared before the action, not after: another action may fail while this one runs.
        dismissActionError()
        try {
            action()
            refresh()
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            _state.update { it.copy(actionError = "$failure: ${e.message}") }
        }
    }

    private companion object {
        /** How many finished tasks the Done section shows for each owner. */
        const val DONE_LIMIT = 30
    }
}

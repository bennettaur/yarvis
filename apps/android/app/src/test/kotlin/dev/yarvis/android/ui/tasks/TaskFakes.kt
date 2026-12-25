package dev.yarvis.android.ui.tasks

import dev.yarvis.android.api.NewTask
import dev.yarvis.android.api.TaskOwner
import dev.yarvis.android.api.TaskScope
import dev.yarvis.android.api.TasksApi
import dev.yarvis.android.api.UserTask
import kotlinx.coroutines.CompletableDeferred

/** Records every call in [calls], in order, as `name:args`. */
class FakeTasksApi : TasksApi {
    val calls = mutableListOf<String>()
    var open = mapOf<TaskOwner, List<UserTask>>()
    var done = mapOf<TaskOwner, List<UserTask>>()
    var loadFailure: Exception? = null
    var actionFailure: Exception? = null

    /** Holds an owner's open tasks back until completed. */
    val openGates = mutableMapOf<TaskOwner, CompletableDeferred<Unit>>()

    /** Holds complete, reopen and delete back until completed. */
    var changeGate: CompletableDeferred<Unit>? = null

    /** Holds [createTask] back until completed. */
    var createGate: CompletableDeferred<Unit>? = null

    override suspend fun openUserTasks(owner: TaskOwner): List<UserTask> {
        calls += "open:$owner"
        openGates[owner]?.await()
        loadFailure?.let { throw it }
        return open[owner].orEmpty()
    }

    override suspend fun doneUserTasks(owner: TaskOwner, limit: Int): List<UserTask> {
        calls += "done:$owner:$limit"
        return done[owner].orEmpty()
    }

    override suspend fun createTask(new: NewTask) {
        createGate?.await()
        act("create:$new")
    }

    override suspend fun completeTask(id: String) = change("complete:$id")

    override suspend fun reopenTask(id: String) = change("reopen:$id")

    override suspend fun deleteTask(id: String) = change("delete:$id")

    private suspend fun change(call: String) {
        changeGate?.await()
        act(call)
    }

    private fun act(call: String) {
        calls += call
        actionFailure?.let { throw it }
    }
}

fun task(
    id: String,
    scope: TaskScope = TaskScope.Daily,
    target: String? = null,
    status: String = "open",
    owner: TaskOwner = TaskOwner.User,
    reporter: String = "user",
    completedAt: String? = null,
) = UserTask(id, id, status, scope, target, owner = owner, reporter = reporter, completedAt = completedAt)

package dev.yarvis.android.api

import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable

/** The server's task-list routes behind `/api/sidecar`. */
interface TasksApi {
    suspend fun openUserTasks(owner: TaskOwner): List<UserTask>

    /** The most recently finished tasks, newest first. */
    suspend fun doneUserTasks(owner: TaskOwner, limit: Int): List<UserTask>

    /** Adds one of the user's own tasks. */
    suspend fun createTask(new: NewTask)
    suspend fun completeTask(id: String)
    suspend fun reopenTask(id: String)
    suspend fun deleteTask(id: String)
}

/** Whose job a task is: the user's, or one the assistant took on itself. */
@Serializable
enum class TaskOwner {
    @SerialName("user")
    User,

    @SerialName("yarvis")
    Yarvis,
}

@Serializable
enum class TaskScope {
    @SerialName("daily")
    Daily,

    @SerialName("weekly")
    Weekly,
}

/** A task as the Tasks page shows it. [WorkspaceTask] is the smaller shape a workspace links. */
@Serializable
data class UserTask(
    val id: String,
    val title: String,
    /** `open` or `done`. */
    val status: String,
    val scope: TaskScope,
    /** `YYYY-MM-DD`, or null for a task with no fixed day. */
    val targetDate: String? = null,
    val notes: String? = null,
    val owner: TaskOwner = TaskOwner.User,
    /** Who wrote it down: `user`, `yarvis`, or `agent` for a coding agent. */
    val reporter: String = "user",
    /** What a coding agent calls itself, such as "claude-code". Unverified. */
    val reporterName: String? = null,
    /** `in_progress`, `blocked` or `wont_do`. */
    val stage: String? = null,
    /** `urgent`, `high`, `medium` or `low`. */
    val priority: String? = null,
    val dueAt: String? = null,
    val completedAt: String? = null,
    /** Oldest first. */
    val progress: List<ProgressNote> = emptyList(),
) {
    val isDone: Boolean get() = status == "done"
}

@Serializable
data class ProgressNote(val at: String, val text: String)

/** What the add form sends (`POST /api/tasks`). */
@Serializable
data class NewTask(val title: String, val scope: TaskScope, val targetDate: String? = null)

@Serializable
internal data class TaskStatusPatch(val status: String)

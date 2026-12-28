package dev.yarvis.android.api

import kotlinx.serialization.Serializable

/** The user's scheduled jobs, the jobs Yarvis ships, what the assistant scheduled in a chat, and new watches. */
interface AutomationsApi {
    suspend fun scheduledJobs(): List<ScheduledJobStatus>
    suspend fun createScheduledJob(job: ScheduledJobInput): ScheduledJob
    suspend fun updateScheduledJob(id: String, job: ScheduledJobInput): ScheduledJob
    suspend fun setScheduledJobEnabled(id: String, enabled: Boolean)
    suspend fun deleteScheduledJob(id: String)

    /** Newest first. */
    suspend fun scheduledJobRuns(id: String): List<ScheduledJobRun>

    /** Answers only once the run ends, which can take many minutes. The run goes on if the caller stops waiting. */
    suspend fun runScheduledJob(id: String): JobRunOutcome

    suspend fun builtInJobs(): List<BuiltInJob>

    /** Answers only once the run ends, like [runScheduledJob]. */
    suspend fun runBuiltInJob(name: String): JobRunOutcome

    /** The specialists a job's prompt can be given to. */
    suspend fun jobSpecialists(): List<Specialist>

    /** The tasks of every chat that haven't run yet, soonest first. */
    suspend fun chatTasks(): List<ChatTask>

    /** The server refuses it while a pass is working on the task. */
    suspend fun cancelChatTask(id: String)

    /** Heads-down passes look for [condition] and tell the user about it once. */
    suspend fun createWatch(title: String, condition: String)
}

/** Which agent runs a job. [specialist] goes with "yarvis", and the fields after it with "claude-code". */
@Serializable
data class JobTarget(
    /** "yarvis" or "claude-code". */
    val kind: String,
    val specialist: String? = null,
    /** The absolute folder the headless session starts in. */
    val cwd: String? = null,
    val model: String? = null,
    val permissionMode: String? = null,
)

@Serializable
data class ScheduledJob(
    val id: String,
    val name: String,
    val description: String? = null,
    val cron: String,
    val prompt: String,
    val enabled: Boolean,
    val target: JobTarget,
)

/** A job as the editor sends it. Fields left null are cleared. */
@Serializable
data class ScheduledJobInput(
    val name: String,
    val description: String?,
    val cron: String,
    val prompt: String,
    val enabled: Boolean,
    val target: JobTarget,
)

@Serializable
data class ScheduledJobRun(
    val id: String,
    /** "schedule" or "manual". */
    val trigger: String,
    /** "running", "ok" or "error". */
    val status: String,
    val output: String? = null,
    val error: String? = null,
    val startedAt: String,
    val finishedAt: String? = null,
)

@Serializable
data class ScheduledJobStatus(
    val job: ScheduledJob,
    val nextRunAt: String? = null,
    /** False when the saved schedule can't be read, so the job never runs. */
    val cronValid: Boolean = true,
    val lastRun: ScheduledJobRun? = null,
    val running: Boolean = false,
)

/** [status] is "ok", "error", "skipped", or "busy" when the job was already running. */
@Serializable
data class JobRunOutcome(val status: String, val detail: String? = null)

/** [kind] is "interval", with [everyMs], or "daily", with [hour]. */
@Serializable
data class JobSchedule(val kind: String, val everyMs: Long = 0, val hour: Int = 0)

/** A job Yarvis ships as code. */
@Serializable
data class BuiltInJob(
    val name: String,
    val description: String = "",
    val schedule: JobSchedule,
    val lastFinishedAt: String? = null,
    val lastStatus: String? = null,
    val lastError: String? = null,
    val running: Boolean = false,
    val due: Boolean = false,
    val nextRunAt: String? = null,
)

/** A "decision" specialist picks an option, so it can't run a prompt. */
@Serializable
data class Specialist(val name: String, val enabled: Boolean = true, val kind: String? = null)

/** A prompt the assistant scheduled for itself. A model wrote the title and the prompt. */
@Serializable
data class ChatTask(
    val id: String,
    val title: String,
    val prompt: String,
    val dueAt: String,
    val createdAt: String,
    /** Goes to the next heads-down pass after [dueAt] instead of running in its chat. */
    val wakesPass: Boolean = false,
)

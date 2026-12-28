package dev.yarvis.android.ui.automations

import dev.yarvis.android.api.AutomationsApi
import dev.yarvis.android.api.BuiltInJob
import dev.yarvis.android.api.ChatTask
import dev.yarvis.android.api.JobRunOutcome
import dev.yarvis.android.api.JobTarget
import dev.yarvis.android.api.ScheduledJob
import dev.yarvis.android.api.ScheduledJobInput
import dev.yarvis.android.api.ScheduledJobRun
import dev.yarvis.android.api.ScheduledJobStatus
import dev.yarvis.android.api.Specialist
import kotlinx.coroutines.CompletableDeferred

fun job(name: String, enabled: Boolean = true) =
    ScheduledJob(name, name, cron = "0 9 * * *", prompt = "Do $name", enabled = enabled, target = JobTarget("yarvis"))

fun jobRun(id: String, status: String = "ok", finishedAt: String? = "2026-12-07T10:00:12Z") =
    ScheduledJobRun(id, trigger = "manual", status = status, startedAt = "2026-12-07T10:00:00Z", finishedAt = finishedAt)

/** Records every change in [calls], in order, as `name:args`. */
class FakeAutomationsApi : AutomationsApi {
    val calls = mutableListOf<String>()
    var jobs = listOf<ScheduledJobStatus>()
    var runs = listOf<ScheduledJobRun>()
    var tasks = listOf<ChatTask>()
    var builtIn = listOf<BuiltInJob>()
    var outcome = JobRunOutcome("ok")
    var jobsError: Exception? = null

    /** Thrown by every change until cleared. */
    var actionError: Exception? = null

    /** While set, changes wait on it before they answer. */
    var actionGate: CompletableDeferred<Unit>? = null
    var jobLoads = 0

    /** While set, the jobs read waits on it, after it has taken its answer. */
    var jobsGate: CompletableDeferred<Unit>? = null

    private suspend fun change(call: String) {
        calls += call
        actionGate?.await()
        actionError?.let { throw it }
    }

    override suspend fun scheduledJobs(): List<ScheduledJobStatus> {
        jobLoads++
        jobsError?.let { throw it }
        val answer = jobs
        jobsGate?.await()
        return answer
    }

    private fun saved(id: String, input: ScheduledJobInput) = ScheduledJobStatus(
        ScheduledJob(id, input.name, input.description, input.cron, input.prompt, input.enabled, input.target),
    )

    override suspend fun createScheduledJob(job: ScheduledJobInput): ScheduledJob {
        change("create:${job.name}")
        return saved("new", job).also { jobs = jobs + it }.job
    }

    override suspend fun updateScheduledJob(id: String, job: ScheduledJobInput): ScheduledJob {
        change("update:$id:${job.name}")
        return saved(id, job).also { new -> jobs = jobs.map { if (it.job.id == id) new else it } }.job
    }

    override suspend fun setScheduledJobEnabled(id: String, enabled: Boolean) {
        change("enable:$id:$enabled")
        jobs = jobs.map { if (it.job.id == id) it.copy(job = it.job.copy(enabled = enabled)) else it }
    }

    override suspend fun deleteScheduledJob(id: String) {
        change("delete:$id")
        jobs = jobs.filterNot { it.job.id == id }
    }

    override suspend fun scheduledJobRuns(id: String) = runs

    override suspend fun runScheduledJob(id: String): JobRunOutcome {
        change("run:$id")
        return outcome
    }

    var builtInLoads = 0

    override suspend fun builtInJobs(): List<BuiltInJob> {
        builtInLoads++
        return builtIn
    }

    override suspend fun runBuiltInJob(name: String): JobRunOutcome {
        change("run-built-in:$name")
        return outcome
    }

    override suspend fun jobSpecialists() = listOf(Specialist("researcher"))

    override suspend fun chatTasks() = tasks

    override suspend fun cancelChatTask(id: String) = change("cancel:$id")

    override suspend fun createWatch(title: String, condition: String) = change("watch:$title:$condition")
}

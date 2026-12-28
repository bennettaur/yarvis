package dev.yarvis.android.ui.automations

import dev.yarvis.android.api.JobTarget
import dev.yarvis.android.api.NewHeadsDownRoutine
import dev.yarvis.android.api.ScheduledJob
import dev.yarvis.android.api.ScheduledJobInput
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.contentOrNull

/** The kinds the user can add. Only the assistant schedules chat tasks. */
enum class NewKind(val label: String, val hint: String) {
    Job("Job", "A prompt on a cron schedule. Every run's answer is kept."),
    Routine("Routine", "Something heads-down passes keep doing for you."),
    Watch("Watch", "One thing heads down looks for and tells you about once."),
}

// ---- jobs ----

val CRON_PRESETS = listOf(
    "Hourly" to "0 * * * *",
    "Weekday mornings" to "0 9 * * 1-5",
    "Daily at 18:00" to "0 18 * * *",
    "Monday mornings" to "0 9 * * 1",
)

/** The modes `claude --permission-mode` accepts. Mirrors `CLAUDE_PERMISSION_MODES` in the server, which validates. */
val CLAUDE_PERMISSION_MODES = listOf("acceptEdits", "auto", "bypassPermissions", "manual", "dontAsk", "plan")

/** Modes that let a headless run act without asking anyone, which the editor warns about. */
val UNATTENDED_PERMISSION_MODES = setOf("bypassPermissions", "dontAsk")

val EMPTY_JOB = ScheduledJobInput(
    name = "",
    description = null,
    cron = "0 9 * * 1-5",
    prompt = "",
    enabled = true,
    target = JobTarget("yarvis"),
)

fun jobInputFrom(job: ScheduledJob) = ScheduledJobInput(job.name, job.description, job.cron, job.prompt, job.enabled, job.target)

fun canSaveJob(job: ScheduledJobInput): Boolean = job.name.isNotBlank() && job.cron.isNotBlank() && job.prompt.isNotBlank()

// ---- watches ----

data class WatchForm(val title: String = "", val condition: String = "") {
    val ready: Boolean get() = title.isNotBlank() && condition.isNotBlank()
}

// ---- routines ----

/** A `config:` value, which is a string or a list of them. */
fun routineConfigValue(value: JsonElement): String = when (value) {
    is JsonArray -> value.joinToString(", ", transform = ::routineConfigValue)
    is JsonPrimitive -> value.contentOrNull.orEmpty()
    else -> value.toString()
}

/** What the new routine form holds while the user fills it in. */
data class RoutineForm(
    val name: String = "",
    val description: String = "",
    val once: Boolean = false,
    val every: String = "1d",
    val workingHours: Boolean = false,
    val nightShift: String = "run",
    /** Comma-separated tool names. */
    val tools: String = "",
    val body: String = "",
) {
    val ready: Boolean get() = name.isNotBlank() && description.isNotBlank() && body.isNotBlank()

    fun toRoutine() = NewHeadsDownRoutine(
        name = name.trim(),
        description = description.trim(),
        every = if (once) null else every.trim(),
        once = true.takeIf { once },
        workingHours = true.takeIf { workingHours },
        nightShift = nightShift.takeIf { it != "run" },
        tools = tools.split(',').map { it.trim() }.filter { it.isNotEmpty() }.ifEmpty { null },
        body = body,
    )
}

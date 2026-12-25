package dev.yarvis.android.ui.tasks

import android.text.format.DateFormat
import dev.yarvis.android.api.ProgressNote
import dev.yarvis.android.api.TaskOwner
import dev.yarvis.android.api.TaskScope
import dev.yarvis.android.api.UserTask
import java.time.DateTimeException
import java.time.Instant
import java.time.LocalDate
import java.time.OffsetDateTime
import java.time.ZoneId
import java.time.ZoneOffset
import java.time.format.DateTimeFormatter
import java.time.format.FormatStyle
import java.time.format.TextStyle
import java.time.temporal.ChronoUnit
import java.util.Locale

/** Whose tasks the page shows. */
enum class OwnerFilter(val label: String, val owners: List<TaskOwner>) {
    Mine("Mine", listOf(TaskOwner.User)),
    Yarvis("Yarvis", listOf(TaskOwner.Yarvis)),
    All("All", listOf(TaskOwner.User, TaskOwner.Yarvis)),
}

enum class SectionAccent { Indigo, Violet, Emerald, Zinc }

data class TaskSection(
    val title: String,
    val caption: String?,
    val tasks: List<UserTask>,
    val accent: SectionAccent,
    /** Each row says whose it is, where the two owners' tasks are mixed. */
    val showOwner: Boolean = false,
)

/** The user's open tasks, sorted into the page's groups. */
data class TaskGroups(
    val overdue: List<UserTask>,
    val today: List<UserTask>,
    /** Daily tasks dated after today. */
    val upcoming: List<UserTask>,
    /** Weekly tasks and undated daily ones, unless overdue. */
    val weekly: List<UserTask>,
    /** What coding agents added, whatever its date, so a busy agent can't bury what the user planned. */
    val fromAgents: List<UserTask>,
)

/** Every task lands in exactly one group, so none drops off the page. */
fun groupTasks(tasks: List<UserTask>, today: String): TaskGroups {
    val overdue = mutableListOf<UserTask>()
    val due = mutableListOf<UserTask>()
    val upcoming = mutableListOf<UserTask>()
    val weekly = mutableListOf<UserTask>()
    val fromAgents = mutableListOf<UserTask>()
    for (task in tasks) {
        val target = task.targetDate
        val group = when {
            task.reporter == "agent" -> fromAgents
            isOverdue(target, today) -> overdue
            task.scope == TaskScope.Weekly || target == null -> weekly
            target == today -> due
            else -> upcoming
        }
        group += task
    }
    return TaskGroups(overdue = overdue, today = due, upcoming = upcoming, weekly = weekly, fromAgents = fromAgents)
}

/** The page's sections, top to bottom. Today, This week and Yarvis's tasks show even when empty. */
fun taskSections(filter: OwnerFilter, open: List<UserTask>, done: List<UserTask>, today: String): List<TaskSection> = buildList {
    if (TaskOwner.User in filter.owners) {
        val groups = groupTasks(open.filter { it.owner == TaskOwner.User }, today)
        if (groups.overdue.isNotEmpty()) {
            add(TaskSection("Overdue", "Carry over or complete to clear", groups.overdue, SectionAccent.Zinc))
        }
        add(TaskSection("Today", null, groups.today, SectionAccent.Indigo))
        if (groups.upcoming.isNotEmpty()) {
            add(TaskSection("Upcoming", "Due on a later day", groups.upcoming, SectionAccent.Indigo))
        }
        add(TaskSection("This week", "No fixed day", groups.weekly, SectionAccent.Violet))
        if (groups.fromAgents.isNotEmpty()) {
            add(
                TaskSection(
                    "From coding agents",
                    "Work a coding session left for you or a later session",
                    groups.fromAgents,
                    SectionAccent.Zinc,
                ),
            )
        }
    }
    if (TaskOwner.Yarvis in filter.owners) {
        add(
            TaskSection(
                "Yarvis's tasks",
                "What the assistant has taken on itself",
                open.filter { it.owner == TaskOwner.Yarvis },
                SectionAccent.Emerald,
            ),
        )
    }
    if (done.isNotEmpty()) {
        add(
            TaskSection(
                "Done",
                "Recently finished. Click the check to reopen one.",
                done,
                SectionAccent.Zinc,
                showOwner = filter == OwnerFilter.All,
            ),
        )
    }
}

/** Today as `YYYY-MM-DD`. It's the UTC day, as on the web, so every client dates and groups a task the same way. */
fun taskToday(now: Instant = Instant.now()): String = now.atOffset(ZoneOffset.UTC).toLocalDate().toString()

fun isOverdue(target: String?, today: String): Boolean = target != null && target < today

/**
 * The date chip: Today, Tomorrow, Yesterday, a weekday within the week ahead, "3d ago", or a date such as "Oct 14".
 * [monthDay] gives a locale's pattern for that date, since some put the day first.
 */
fun describeTaskDate(
    target: String,
    today: String,
    locale: Locale = Locale.getDefault(),
    monthDay: (Locale) -> String = { DateFormat.getBestDateTimePattern(it, "MMMd") },
): String {
    val (day, days) = try {
        val day = LocalDate.parse(target)
        day to ChronoUnit.DAYS.between(LocalDate.parse(today), day)
    } catch (_: DateTimeException) {
        return target
    }
    return when {
        days == 0L -> "Today"
        days == 1L -> "Tomorrow"
        days == -1L -> "Yesterday"
        days in 2..6 -> day.dayOfWeek.getDisplayName(TextStyle.FULL, locale)
        days < 0 -> "${-days}d ago"
        else -> DateTimeFormatter.ofPattern(monthDay(locale), locale).format(day)
    }
}

/** A server timestamp as a short local date, or as it came when it can't be read. */
fun shortDate(iso: String, zone: ZoneId = ZoneId.systemDefault(), locale: Locale = Locale.getDefault()): String = try {
    DateTimeFormatter.ofLocalizedDate(FormatStyle.SHORT).withLocale(locale).format(OffsetDateTime.parse(iso).atZoneSameInstant(zone))
} catch (_: DateTimeException) {
    iso
}

fun stageLabel(stage: String): String = when (stage) {
    "in_progress" -> "In progress"
    "blocked" -> "Blocked"
    "wont_do" -> "Won't do"
    else -> stage
}

/** Who added a task, when it wasn't the user. */
fun reporterLabel(task: UserTask): String? = when {
    task.owner == TaskOwner.Yarvis || task.reporter == "user" -> null
    task.reporter == "yarvis" -> "Added by Yarvis"
    else -> "Added by ${task.reporterName ?: "a coding agent"}"
}

/** The user knows what their own notes say; someone else's need reading. */
fun shownNotes(task: UserTask): String? = task.notes?.takeIf { task.reporter != "user" && it.isNotEmpty() }

/** An open task's last three notes: they say what a blocked one waits on. */
fun recentProgress(task: UserTask): List<ProgressNote> = if (task.isDone) emptyList() else task.progress.takeLast(3)

/** The assistant's own tasks aren't work to open a workspace for. */
fun canWorkOn(task: UserTask): Boolean = !task.isDone && task.owner == TaskOwner.User

/** Yarvis's tasks ask first, since the user may not know what one is for. The user's own are deleted at once. */
fun asksBeforeDelete(task: UserTask): Boolean = task.owner == TaskOwner.Yarvis

/**
 * The name to suggest for a task's workspace. It heads the instructions the
 * workspace's sessions load, so an agent's title stays out of it.
 */
fun workspaceNameFor(task: UserTask): String = if (task.reporter == "agent") "Task ${task.id.take(8)}" else task.title

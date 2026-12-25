package dev.yarvis.android.ui.tasks

import dev.yarvis.android.api.ProgressNote
import dev.yarvis.android.api.TaskOwner
import dev.yarvis.android.api.TaskScope
import dev.yarvis.android.api.UserTask
import java.time.Instant
import java.time.ZoneId
import java.util.Locale
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class TaskRulesTest {
    private val today = "2026-11-27"

    private val daily = task("today", target = today)
    private val yarvis = task("y", owner = TaskOwner.Yarvis, reporter = "yarvis")
    private val finished = task("done", status = "done")

    private fun titles(filter: OwnerFilter, open: List<UserTask>, done: List<UserTask> = emptyList()) =
        taskSections(filter, open, done, today).map { it.title }

    @Test
    fun `every task lands in exactly one group`() {
        val groups = groupTasks(
            listOf(
                task("late-daily", target = "2026-11-20"),
                task("late-weekly", TaskScope.Weekly, "2026-11-26"),
                daily,
                task("friday", target = "2026-11-28"),
                task("weekly-dated", TaskScope.Weekly, "2026-11-30"),
                task("weekly", TaskScope.Weekly),
                task("undated-daily"),
                task("agent", target = "2026-11-20", reporter = "agent"),
            ),
            today,
        )

        assertEquals(listOf("late-daily", "late-weekly"), groups.overdue.map { it.id })
        assertEquals(listOf("today"), groups.today.map { it.id })
        assertEquals(listOf("friday"), groups.upcoming.map { it.id })
        assertEquals(listOf("weekly-dated", "weekly", "undated-daily"), groups.weekly.map { it.id })
        assertEquals(listOf("agent"), groups.fromAgents.map { it.id })
    }

    @Test
    fun `Today and This week always show, the rest only with something in them`() {
        assertEquals(listOf("Today", "This week"), titles(OwnerFilter.Mine, emptyList()))
        assertEquals(
            listOf("Overdue", "Today", "Upcoming", "This week", "From coding agents", "Done"),
            titles(
                OwnerFilter.Mine,
                listOf(task("late", target = "2026-11-01"), task("later", target = "2026-12-01"), task("a", reporter = "agent")),
                listOf(finished),
            ),
        )
    }

    @Test
    fun `the filter picks whose sections show, and only All says whose a done task is`() {
        assertEquals(listOf("Yarvis's tasks"), titles(OwnerFilter.Yarvis, listOf(yarvis)))

        val all = taskSections(OwnerFilter.All, listOf(daily, yarvis), listOf(finished), today)
        assertEquals(listOf("Today", "This week", "Yarvis's tasks", "Done"), all.map { it.title })
        assertEquals(listOf("today"), all[0].tasks.map { it.id })
        assertEquals(listOf("y"), all[2].tasks.map { it.id })
        assertTrue(all[3].showOwner)
        assertFalse(taskSections(OwnerFilter.Mine, emptyList(), listOf(finished), today).last().showOwner)
    }

    @Test
    fun `today is the UTC day`() {
        // 20:00 in Toronto on the 27th.
        assertEquals("2026-11-28", taskToday(Instant.parse("2026-11-28T01:00:00Z")))
    }

    @Test
    fun `dates read relative to today`() {
        fun label(target: String) = describeTaskDate(target, today, Locale.US) { "MMM d" }
        assertEquals("Today", label("2026-11-27"))
        assertEquals("Tomorrow", label("2026-11-28"))
        assertEquals("Yesterday", label("2026-11-26"))
        assertEquals("Thursday", label("2026-12-03"))
        assertEquals("Dec 4", label("2026-12-04"))
        assertEquals("3d ago", label("2026-11-24"))
        assertEquals("soon", label("soon"))
        assertEquals("4 Dec", describeTaskDate("2026-12-04", today, Locale.UK) { "d MMM" })
    }

    @Test
    fun `a timestamp shows as the local day`() {
        val toronto = ZoneId.of("America/Toronto")
        assertEquals("11/27/26", shortDate("2026-11-28T01:00:00.000Z", toronto, Locale.US))
        assertEquals("later", shortDate("later", toronto, Locale.US))
    }

    @Test
    fun `it says who added a task when that wasn't the user`() {
        assertNull(reporterLabel(daily))
        assertNull(reporterLabel(yarvis))
        assertEquals("Added by Yarvis", reporterLabel(task("a", reporter = "yarvis")))
        assertEquals("Added by a coding agent", reporterLabel(task("a", reporter = "agent")))
        assertEquals("Added by claude-code", reporterLabel(task("a", reporter = "agent").copy(reporterName = "claude-code")))
    }

    @Test
    fun `only someone else's notes show`() {
        assertNull(shownNotes(daily.copy(notes = "mine")))
        assertEquals("theirs", shownNotes(yarvis.copy(notes = "theirs")))
    }

    @Test
    fun `an open task shows its last three progress notes, a done one none`() {
        val notes = listOf("a", "b", "c", "d").map { ProgressNote("2026-11-27T10:00:00Z", it) }
        assertEquals(listOf("b", "c", "d"), recentProgress(yarvis.copy(progress = notes)).map { it.text })
        assertTrue(recentProgress(finished.copy(progress = notes)).isEmpty())
    }

    @Test
    fun `workspaces are for the user's open tasks, and only Yarvis's tasks ask before a delete`() {
        assertTrue(canWorkOn(daily))
        assertFalse(canWorkOn(finished))
        assertFalse(canWorkOn(yarvis))
        assertTrue(asksBeforeDelete(yarvis))
        assertFalse(asksBeforeDelete(daily))
    }

    @Test
    fun `an agent's title doesn't name a workspace`() {
        assertEquals("Task 1a2b3c4d", workspaceNameFor(task("1a2b3c4d-5e6f", reporter = "agent")))
        assertEquals("today", workspaceNameFor(daily))
    }
}

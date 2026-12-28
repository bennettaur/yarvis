package dev.yarvis.android.ui.automations

import dev.yarvis.android.api.BuiltInJob
import dev.yarvis.android.api.ChatTask
import dev.yarvis.android.api.HeadsDownRoutine
import dev.yarvis.android.api.HeadsDownRoutines
import dev.yarvis.android.api.HeadsDownRun
import dev.yarvis.android.api.HeadsDownStatus
import dev.yarvis.android.api.JobRunOutcome
import dev.yarvis.android.api.JobSchedule
import dev.yarvis.android.api.JobTarget
import dev.yarvis.android.api.NewHeadsDownRoutine
import dev.yarvis.android.api.ScheduledJobStatus
import dev.yarvis.android.api.WorkStream
import dev.yarvis.android.ui.headsdown.pass
import dev.yarvis.android.ui.headsdown.routine
import dev.yarvis.android.ui.headsdown.run
import dev.yarvis.android.ui.headsdown.timeOfDay
import java.time.LocalDateTime
import java.time.ZoneId
import kotlinx.serialization.json.Json
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class AutomationRulesTest {
    private val now = LocalDateTime.of(2026, 12, 7, 22, 0).atZone(ZoneId.systemDefault()).toInstant()

    /** [hours] from now. */
    private fun at(hours: Double): String = now.plusSeconds((hours * 3600).toLong()).toString()
    private fun at(hours: Int): String = at(hours.toDouble())

    private fun time(hours: Int) = timeOfDay(at(hours))
    private val midnight = "tomorrow ${time(2)}"

    private fun status(name: String, enabled: Boolean = true) = ScheduledJobStatus(job(name, enabled), nextRunAt = at(3))

    private val due = routine("inbox").copy(dueAt = at(-1))
    private val watch = WorkStream("w1", kind = "watch", title = "Release is out", status = "active", priority = "medium")
    private val task = ChatTask("t1", "Check CI", "Look at CI", dueAt = at(1), createdAt = at(-1))
    private val on = HeadsDownStatus(run = run(), nextPassAt = at(2))
    private val off = HeadsDownStatus()

    private fun build(
        jobs: List<ScheduledJobStatus> = emptyList(),
        routines: List<HeadsDownRoutine> = emptyList(),
        perPass: Int = 2,
        streams: List<WorkStream> = emptyList(),
        tasks: List<ChatTask> = emptyList(),
        headsDown: HeadsDownStatus? = on,
        names: Map<String, String> = emptyMap(),
    ) = buildAutomations(
        AutomationsPage(jobs, HeadsDownRoutines(routines, maxRoutinesPerPass = perPass), streams, tasks, headsDown, workspaceNames = names),
        now,
    )

    private fun nextOf(watch: WorkStream, headsDown: HeadsDownStatus? = on) = build(streams = listOf(watch), headsDown = headsDown).single().next
    private fun nextOf(routine: HeadsDownRoutine) = build(routines = listOf(routine)).single().next
    private fun nextOf(task: ChatTask, headsDown: HeadsDownStatus? = on) = build(tasks = listOf(task), headsDown = headsDown).single().next

    @Test
    fun `everything is in one list, soonest first and what has no time last`() {
        val rows = build(
            jobs = listOf(status("sweep"), status("broken").copy(nextRunAt = null, cronValid = false)),
            routines = listOf(due.copy(nextPass = true)),
            streams = listOf(watch.copy(wakeAt = at(5)), watch.copy(id = "s1", kind = "work", title = "A ticket")),
            tasks = listOf(task),
        )
        assertEquals(
            listOf(
                "Chat task" to "Check CI",
                "Routine" to "inbox",
                "Job, Yarvis" to "sweep",
                "Watch" to "Release is out",
                "Job, Yarvis" to "broken",
            ),
            rows.map { it.label to it.title },
        )
        assertEquals("schedule not understood", rows.last().next)
    }

    @Test
    fun `what heads down does runs at the next pass, or the first one after it is due`() {
        assertEquals(midnight, nextOf(due.copy(nextPass = true)))
        assertEquals(midnight, nextOf(watch))
        assertEquals("after tomorrow ${time(4)}", nextOf(watch.copy(wakeAt = at(4))))
        assertEquals(time(1), nextOf(task.copy(wakesPass = true), on.copy(nextPassAt = at(1))))
        // A chat task has its own runner, so heads down being off doesn't matter.
        assertEquals(time(1), nextOf(task, off))
        assertEquals("due now", nextOf(task.copy(dueAt = at(-1)), off))
    }

    @Test
    fun `a row that no pass can run says why and has no time`() {
        val row = build(streams = listOf(watch), headsDown = off).single()
        assertNull(row.nextAt)
        assertEquals("when heads down is on", row.next)
        assertEquals("when heads down resumes", nextOf(watch, on.copy(run = run(pausedAt = at(-1)))))
        val stopping: HeadsDownRun = run(stopAt = at(1))
        assertEquals("not before heads down stops", nextOf(watch, on.copy(run = stopping)))
        assertEquals("not before heads down stops", nextOf(watch, HeadsDownStatus(run = stopping, lastPass = pass("p1"))))
        assertEquals("never: routines per pass is 0", build(routines = listOf(due), perPass = 0).single().next)
    }

    @Test
    fun `passes wait for midnight once the day's are used up`() {
        assertEquals("after $midnight", nextOf(watch, on.copy(nextPassAt = at(0.5), passesToday = 3, maxPassesPerDay = 3)))
    }

    @Test
    fun `a routine says what else holds it back`() {
        assertEquals("in working hours", nextOf(due.copy(heldBy = "working-hours")))
        assertEquals("after night shift", nextOf(due.copy(heldBy = "night-shift")))
        // Held now, but not due until later, when the hours may differ.
        assertEquals("after tomorrow ${time(16)}", nextOf(due.copy(heldBy = "working-hours", dueAt = at(16))))
        assertEquals("after $midnight, waiting for a later pass", nextOf(due.copy(queued = true)))
        assertEquals("after tomorrow ${time(4)}, in working hours", nextOf(due.copy(dueAt = at(4), workingHoursOnly = true)))
        assertEquals("after tomorrow ${time(4)}, not in night shift", nextOf(due.copy(dueAt = at(4), nightShift = "skip")))
        assertEquals("done", nextOf(due.copy(dueAt = null)))
        assertEquals("didn't finish", build(routines = listOf(due.copy(heldBy = "retry", dueAt = at(4)))).single().result!!.text)
    }

    @Test
    fun `the next pass gets only the watches it has room for, longest waiting first`() {
        val streams = (1..6).map { watch.copy(id = "w$it", title = "watch $it", wakeAt = at(-it), createdAt = at(-it)) } +
            // Neither takes a slot: one is paused, the other over before the pass.
            watch.copy(id = "p", title = "paused", pausedAt = at(-1)) +
            watch.copy(id = "e", title = "expired", expiresAt = at(1))
        val next = build(streams = streams).associate { it.title to it.next }
        assertEquals("after $midnight, waiting for a later pass", next["watch 1"])
        for (n in 2..6) assertEquals(midnight, next["watch $n"])
    }

    @Test
    fun `a watch says when it ends before it is checked again`() {
        assertEquals("ends before its next check", nextOf(watch.copy(wakeAt = at(4), expiresAt = at(3))))
        assertEquals("due ${time(1)}", nextOf(watch.copy(wakeAt = at(1)), headsDown = null))
    }

    @Test
    fun `an off row says who turned it off in place of a time`() {
        val off = due.copy(enabled = false, dueAt = null)
        assertEquals("you turned it off", nextOf(off.copy(switchedTo = false)))
        assertEquals("off in your file", nextOf(off.copy(source = "user")))
        assertEquals("ships turned off", nextOf(off))
        assertTrue(shipsOff(off))
        assertFalse(shipsOff(off.copy(switchedTo = false)))
        val rows = build(jobs = listOf(status("a", enabled = false)), streams = listOf(watch.copy(pausedAt = at(-1))))
        assertEquals(listOf(false to "", false to ""), rows.map { it.on to it.next })
        assertTrue(rows.all { it.nextAt == null })
    }

    @Test
    fun `a row says how it last went`() {
        fun result(status: ScheduledJobStatus) = build(jobs = listOf(status)).single().result
        val ran = status("sweep").copy(lastRun = jobRun("r1").copy(finishedAt = at(-3)))
        assertEquals(RowResult("ok 3 hours ago", ResultTone.Ok), result(ran))
        assertEquals(RowResult("failed 3 hours ago", ResultTone.Error), result(ran.copy(lastRun = ran.lastRun!!.copy(status = "error"))))
        assertEquals(RowResult("running", ResultTone.Running), result(ran.copy(running = true)))
        assertNull(result(status("sweep")))
    }

    @Test
    fun `text a model wrote shows hidden characters and names workspaces`() {
        val id = "11111111-1111-1111-1111-111111111111"
        val found = build(streams = listOf(watch.copy(waitingOn = "Still building $id")), names = mapOf(id to "Billing")).single()
        assertEquals("Still building Billing", found.result!!.text)
        assertTrue(build(tasks = listOf(task.copy(title = "Check\u202ECI"))).single().title.contains("U+202E"))
    }

    @Test
    fun `search matches every word against the name, kind and description`() {
        val row = build(routines = listOf(due.copy(description = "Sorts the mail"))).single()
        for (query in listOf("", "INBOX", "routine mail", " mail ")) assertTrue(query, matchesSearch(row, query))
        assertFalse(matchesSearch(row, "mail calendar"))
    }

    @Test
    fun `a shipped routine can't be removed, only turned off`() {
        assertNull(cancelActionOf(AutomationSource.Routine(due)))
        val own = cancelActionOf(AutomationSource.Routine(due.copy(path = "/r/inbox.md")))!!
        assertTrue(own.body.startsWith("This deletes /r/inbox.md."))
        assertEquals("Drop", cancelActionOf(AutomationSource.Watch(watch))!!.label)
    }

    @Test
    fun `details say how often and until when`() {
        assertEquals("every 3h, not done in the last 30 days", describeRoutine(routine("a"), now))
        assertEquals(
            "once, working hours, skip at night, done 1 hour ago, off in your file",
            describeRoutine(
                routine("a", enabled = false).copy(once = true, workingHoursOnly = true, nightShift = "skip", lastDoneAt = at(-1), source = "user"),
                now,
            ),
        )
        assertEquals("every 1h until T", describeWatch(watch.copy(watchEveryMinutes = 60, expiresAt = "T")) { it })
        assertEquals(
            "Scheduled by the assistant on T, to run in a heads-down pass.",
            describeTask(task.copy(createdAt = "T", wakesPass = true)) { it },
        )
    }

    @Test
    fun `runs say how they went and how long they took`() {
        assertEquals("ok, T, manual, 12.0s", describeRun(jobRun("r1")) { "T" })
        assertEquals("running, T, manual", describeRun(jobRun("r1", "running", finishedAt = null)) { "T" })
        assertEquals("Already running.", runNotice(JobRunOutcome("busy")))
        assertEquals("Failed: no detail", runNotice(JobRunOutcome("error")))
        assertEquals("Finished.", runNotice(JobRunOutcome("ok")))
    }

    @Test
    fun `built-in jobs say how often they run and how many failed`() {
        val hourly = BuiltInJob("sync", schedule = JobSchedule("interval", everyMs = 3_600_000), nextRunAt = at(1), lastStatus = "error")
        assertEquals("every 1h, next ${time(1)}", describeBuiltIn(hourly, now))
        assertEquals("every 1h, due now", describeBuiltIn(hourly.copy(due = true), now))
        assertEquals("every minute", describeBuiltIn(hourly.copy(schedule = JobSchedule("interval", everyMs = 60_000), due = true), now))
        assertEquals("daily around 02:00", describeBuiltIn(BuiltInJob("digest", schedule = JobSchedule("daily", hour = 2)), now))
        assertEquals("never run", builtInResult(hourly, now))
        assertEquals("error 1 hour ago", builtInResult(hourly.copy(lastFinishedAt = at(-1)), now))
        assertEquals("Built-in jobs (2), 1 failed", builtInHeading(listOf(hourly, hourly.copy(lastStatus = "ok"))))
    }

    @Test
    fun `the heads-down page counts what is on and names what the next pass runs`() {
        val routines = listOf(due.copy(nextPass = true), routine("b", enabled = false))
        assertEquals("Also on: 1 routine and 0 watches. Next pass runs inbox.", alsoRunsLine(routines, emptyList()))
        val streams = listOf(watch, watch.copy(pausedAt = at(-1)))
        assertEquals("Also on: 0 routines and 1 watch.", alsoRunsLine(emptyList(), streams))
    }

    @Test
    fun `the routine form sends only what differs from the defaults`() {
        val form = RoutineForm(" check ", " Checks ", body = "Look")
        assertTrue(form.ready)
        assertFalse(form.copy(body = " ").ready)
        assertEquals(NewHeadsDownRoutine("check", "Checks", every = "1d", body = "Look"), form.toRoutine())
        assertEquals(
            NewHeadsDownRoutine("check", "Checks", once = true, workingHours = true, nightShift = "skip", tools = listOf("a", "b"), body = "Look"),
            form.copy(once = true, workingHours = true, nightShift = "skip", tools = "a, b,").toRoutine(),
        )
        assertEquals("a, b", routineConfigValue(Json.parseToJsonElement("""["a","b"]""")))
        assertEquals("a", routineConfigValue(Json.parseToJsonElement(""""a"""")))
    }

    @Test
    fun `a job tells its agent apart and needs a name, a schedule and a prompt`() {
        val claude = status("audit").let { it.copy(job = it.job.copy(target = JobTarget("claude-code", cwd = "/tmp"))) }
        assertEquals("Job, Claude Code", build(jobs = listOf(claude)).single().label)
        assertFalse(canSaveJob(EMPTY_JOB))
        assertFalse(canSaveJob(jobInputFrom(claude.job).copy(cron = " ")))
        assertTrue(canSaveJob(jobInputFrom(claude.job)))
    }
}

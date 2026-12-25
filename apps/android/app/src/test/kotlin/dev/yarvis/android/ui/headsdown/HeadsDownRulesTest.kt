package dev.yarvis.android.ui.headsdown

import dev.yarvis.android.api.ConversationEntry
import dev.yarvis.android.api.ConversationMessage
import dev.yarvis.android.api.FailedCall
import dev.yarvis.android.api.HeadsDownAnswer
import dev.yarvis.android.api.HeadsDownConversation
import dev.yarvis.android.api.HeadsDownMessage
import dev.yarvis.android.api.HeadsDownPassModel
import dev.yarvis.android.api.HeadsDownRoutines
import dev.yarvis.android.api.HeadsDownStatus
import dev.yarvis.android.api.NewHeadsDownRoutine
import dev.yarvis.android.api.RatedTool
import dev.yarvis.android.api.ReviewBacklogItem
import dev.yarvis.android.api.ReviewSlot
import dev.yarvis.android.api.ReviewStream
import dev.yarvis.android.api.SafeToShip
import dev.yarvis.android.api.SeenTool
import dev.yarvis.android.api.ShipLogEntry
import dev.yarvis.android.api.ShipReviewGate
import dev.yarvis.android.api.ShipStageResult
import dev.yarvis.android.api.WorkStreamLink
import dev.yarvis.android.api.WorkStreamLinkRef
import java.time.Instant
import java.time.LocalTime
import java.time.ZonedDateTime
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class HeadsDownRulesTest {
    private val now = Instant.parse("2026-12-20T12:00:00Z")
    private val same = { iso: String -> iso }

    @Test
    fun `times read relative to now`() {
        assertEquals("in 2 hours", relativeToNow("2026-12-20T14:00:00Z", now))
        assertEquals("1 minute ago", relativeToNow("2026-12-20T11:59:00Z", now))
        assertEquals("tomorrow", relativeToNow("2026-12-21T12:00:00Z", now))
        assertEquals("yesterday", relativeToNow("2026-12-19T12:00:00Z", now))
        assertEquals("3 days ago", relativeToNow("2026-12-17T12:00:00Z", now))
        assertEquals("now", relativeToNow("2026-12-20T12:00:00Z", now))
        assertEquals("", relativeToNow(null, now))
        assertEquals("", relativeToNow("soon", now))
    }

    @Test
    fun `a stop time is today's, or tomorrow's once today's has passed`() {
        val clock = ZonedDateTime.parse("2026-12-20T16:00:00-05:00[America/Toronto]")
        assertEquals("2026-12-20T22:00:00Z", nextOccurrence(LocalTime.of(17, 0), clock))
        assertEquals("2026-12-21T14:00:00Z", nextOccurrence(LocalTime.of(9, 0), clock))
        assertEquals("2026-12-21T21:00:00Z", nextOccurrence(LocalTime.of(16, 0), clock))

        val beforeSpring = ZonedDateTime.parse("2026-03-07T10:00:00-05:00[America/Toronto]")
        assertEquals("2026-03-08T13:00:00Z", nextOccurrence(LocalTime.of(9, 0), beforeSpring))
    }

    @Test
    fun `clock times go to and from the settings' form`() {
        assertEquals("09:05", hhmm(LocalTime.of(9, 5)))
        assertEquals(LocalTime.of(23, 0), parseHhmm("23:00"))
        assertNull(parseHhmm("9am"))
    }

    @Test
    fun `the header says what happens next`() {
        val status = HeadsDownStatus(run = run(), nextPassAt = "14:00", passesToday = 3, maxPassesPerDay = 10)
        fun line(status: HeadsDownStatus, working: Boolean = false) = nextPassLine(status, status.run!!, working, same)

        assertEquals("Sleeping until 14:00", line(status))
        assertEquals("Working now", line(status, working = true))
        assertEquals("No passes until you resume it. Its streams and questions are kept.", line(status.copy(run = run(pausedAt = "x")), working = true))
        assertEquals("Reached today's pass limit. It starts again after midnight.", line(status.copy(passesToday = 10)))
        assertEquals("Starting its first pass", line(status.copy(nextPassAt = null)))
        assertEquals("No more passes before it stops", line(status.copy(nextPassAt = null, lastPass = pass("p1"), run = run(stopAt = "x"))))
        assertEquals("Passes today: 3 of 10", passesTodayLine(status))
        assertEquals("Passes today: 3", passesTodayLine(status.copy(maxPassesPerDay = null)))
    }

    @Test
    fun `it can be woken only when a pass could start`() {
        val status = HeadsDownStatus(run = run(), passesToday = 1, maxPassesPerDay = 2)
        assertTrue(canWake(status, working = false))
        assertFalse(canWake(status, working = true))
        assertFalse(canWake(status.copy(run = run(pausedAt = "x")), working = false))
        assertFalse(canWake(status.copy(passesToday = 2), working = false))
        assertFalse(canWake(status.copy(run = null), working = false))
    }

    @Test
    fun `the model line says where the model comes from`() {
        assertEquals("Model: sonnet (anthropic, set in Settings)", modelLine(HeadsDownPassModel("anthropic", "sonnet", "saved")))
        assertEquals("Model: sonnet (anthropic, the default chat model)", modelLine(HeadsDownPassModel("anthropic", "sonnet", "default")))
        assertEquals("Model: none available. Add a provider key in Settings.", modelLine(null))
    }

    @Test
    fun `only an MCP tool's approval can be allowed from now on`() {
        val approval = toolApproval("q")
        assertEquals(SeenTool("mcp:slack:send", "h1"), allowableTool(approval))
        assertNull(allowableTool(approval.copy(toolHash = null)))
        assertNull(allowableTool(approval.copy(action = "merge_pr")))
        assertNull(allowableTool(approval.copy(kind = "question")))
    }

    @Test
    fun `allowing a tool does nothing when it is high risk, changed or gone`() {
        val tool = SeenTool("mcp:slack:send", "h1")
        assertFalse(alwaysAsks(tool, RatedTool("h1")))
        assertFalse(alwaysAsks(tool, RatedTool("h1", suggestedRisk = "high", confirmedRisk = "write")))
        assertTrue(alwaysAsks(tool, RatedTool("h1", suggestedRisk = "high")))
        assertTrue(alwaysAsks(tool, RatedTool("h1", suggestedRisk = "read", confirmedRisk = "high")))
        assertTrue(alwaysAsks(tool, RatedTool("h2")))
        assertTrue(alwaysAsks(tool, null))

        assertTrue(canAlwaysAllow(toolApproval("q"), emptySet()))
        assertFalse(canAlwaysAllow(toolApproval("q"), setOf(tool)))
        assertFalse(canAlwaysAllow(question("q", kind = "approval", action = "merge_pr"), emptySet()))
    }

    @Test
    fun `a call's arguments show their invisible characters as escapes`() {
        val shown = argumentsText(JsonObject(mapOf("to" to JsonPrimitive("a\u202eb\u3164c\u2028d\udb40\udd00é"))))
        assertEquals("{\n    \"to\": \"a\\u202eb\\u3164c\\u2028d\\udb40\\udd00é\"\n}", shown)
    }

    @Test
    fun `answers read as the user gave them`() {
        assertEquals(HeadsDownAnswer("deny", null), denial("  "))
        assertEquals(HeadsDownAnswer("deny", "Wait"), denial(" Wait "))
        assertEquals("Waiting for your answer under Needs you", describeAnswer(question("q")))
        assertEquals("Dismissed", describeAnswer(question("q", status = "dismissed")))
        assertEquals("You answered: deny (Wait)", describeAnswer(question("q", status = "answered", choice = "deny", answer = "Wait")))
        assertEquals("You answered: Yes", describeAnswer(question("q", status = "answered", answer = "Yes")))
    }

    @Test
    fun `a pass says how it ended and what failed`() {
        val done = pass("p").copy(sleepMinutes = 20, sleepReason = "waiting on CI", callCount = 3, failedCalls = listOf(FailedCall("merge", "gh", "403"), FailedCall("send", noResult = true)))
        assertEquals("Then slept 20 min (waiting on CI)", describeSleep(done))
        assertEquals("Stopped by you", describeSleep(done.copy(sleepReason = "stopped by you")))
        assertEquals("Stopped at the stop time", describeSleep(done.copy(sleepReason = "reached the stop time")))
        assertNull(describeSleep(pass("p")))
        assertEquals("3 tool calls · 1 failed · 1 with no result", describeCalls(done))
        assertNull(describeCalls(pass("p")))
        assertEquals(listOf("gh/merge: 403", "send: no result"), done.failedCalls.map(::describeFailedCall))
        assertEquals(listOf("p"), finishedPasses(listOf(pass("live", finishedAt = null), pass("p"))).map { it.id })
        assertEquals("Show 1 earlier pass", earlierPassesLabel(1))
        assertEquals("Show 2 earlier passes", earlierPassesLabel(2))
    }

    @Test
    fun `the live pass's saved first try isn't shown twice`() {
        val said = ConversationEntry("yarvis-message", message = ConversationMessage("m", "", passId = "p1"))
        assertTrue(shownLive(said, "p1"))
        assertFalse(shownLive(said, "p2"))
        assertFalse(shownLive(said, null))
        assertFalse(shownLive(said.copy(type = "user-message"), "p1"))
    }

    @Test
    fun `the reply hint says when it is read`() {
        val hint = "A reply doesn't approve anything waiting for you: answer that under Needs you."
        assertEquals("The next pass reads this. $hint", replyHint(null))
        assertEquals("The next pass reads this. $hint", replyHint(HeadsDownConversation(run = run())))
        assertEquals("Heads-down mode is off, so this waits for the next run. $hint", replyHint(HeadsDownConversation(run = null)))
    }

    @Test
    fun `a stream's status, comments and watch read in words`() {
        assertEquals("Waiting on you", streamStatusLabel("waiting-on-user"))
        assertEquals("odd", streamStatusLabel("odd"))
        val comment = HeadsDownMessage("c", "Hi", "")
        assertEquals("not read yet", commentReadState(comment, streamPaused = false))
        assertEquals("waits until you resume this", commentReadState(comment, streamPaused = true))
        assertEquals("read", commentReadState(comment.copy(seenAt = "x"), streamPaused = true))

        val watch = stream("s").copy(kind = "watch", watchCondition = "CI is green", watchEveryMinutes = 90, expiresAt = "Friday")
        assertEquals("Watching for: CI is green · checks every 90m · until Friday", watchLine(watch, same))
        assertNull(watchLine(watch.copy(kind = "work"), same))
        assertEquals(listOf("30m", "3h", "1d"), listOf(30, 180, 1440).map(::everyLabel))
        assertTrue(isSnoozed(stream("s").copy(wakeAt = "2026-12-20T13:00:00Z"), now))
        assertFalse(isSnoozed(stream("s").copy(wakeAt = "2026-12-20T11:00:00Z"), now))
    }

    @Test
    fun `a ship stream shows where each stage stands`() {
        val ship = shipOf("acme/api", 12).copy(
            stage = "monitor_production",
            stages = mapOf("ci" to ShipStageResult("done"), "staging_test" to ShipStageResult("skipped"), "deploy" to ShipStageResult("failed")),
            monitorUntil = "14:00",
            log = listOf(ShipLogEntry("ci", "old"), ShipLogEntry("merge", "Merged")),
            reviewGate = ShipReviewGate("met", "abcdef1234", "Clean"),
            safeToShip = SafeToShip("abcdef1234"),
        )
        val chips = shipStageChips(ship).associate { it.label to it.tone }
        assertEquals(ShipTone.Done, chips["CI"])
        assertEquals(ShipTone.Skipped, chips["Staging test (skipped)"])
        assertEquals(ShipTone.Failed, chips["Deploy (failed)"])
        assertEquals(ShipTone.Current, chips["Watch production"])
        assertEquals(ShipTone.Pending, chips["Production test"])
        assertEquals(
            listOf("Review gate met at abcdef1: Clean", "Watching production until 14:00", "Last logged (Merge): Merged"),
            shipNotes(ship, same),
        )
        assertTrue(isShipping(stream("s").copy(ship = ship)))
        assertFalse(isShipping(stream("s").copy(ship = ship.copy(stage = "done"))))
        assertFalse(isShipping(stream("s").copy(ship = ship, status = "dropped")))
        assertFalse(isShipping(stream("s")))
    }

    @Test
    fun `a link says what it is and what was last seen of it`() {
        fun label(ref: WorkStreamLinkRef, title: String? = null, state: String? = null) =
            linkLabel(WorkStreamLink("l", ref, title, state), mapOf("w1" to "api"), same)

        assertEquals("ticket: ABC-1 · In progress", label(WorkStreamLinkRef("ticket", key = "ABC-1"), state = "In progress"))
        assertEquals("pr: Fix it", label(WorkStreamLinkRef("pr", url = "https://x"), title = "Fix it"))
        assertEquals("workspace: api", label(WorkStreamLinkRef("workspace", workspaceId = "W1")))
        assertEquals("workspace: api", label(WorkStreamLinkRef("workspace", workspaceId = "W1"), title = "billing"))
        assertEquals("workspace", label(WorkStreamLinkRef("workspace", workspaceId = "w2"), title = "billing"))
        assertEquals("workspace", label(WorkStreamLinkRef("workspace", workspaceId = "w2")))
        assertEquals("review request, sent 14:00: #dev", label(WorkStreamLinkRef("review-request", conversation = "#dev", sentAt = "14:00")))
    }

    @Test
    fun `a routine says how often it runs and where it stands`() {
        val base = routine("triage")
        assertEquals("every 3h", describeCadence(base))
        assertEquals("once, working hours, skip at night", describeCadence(base.copy(once = true, workingHoursOnly = true, nightShift = "skip")))

        val expected = mapOf(
            base.copy(enabled = false, switchedTo = false) to "Turned off",
            base.copy(enabled = false) to "Off: ships turned off",
            base.copy(enabled = false, source = "user") to "Off in your file",
            base.copy(nextPass = true) to "Runs on the next pass",
            base.copy(queued = true) to "Due, waiting for a free slot",
            base.copy(heldBy = "working-hours") to "Waits for working hours",
            base.copy(heldBy = "night-shift") to "Skipped during night shift",
            base.copy(heldBy = "retry", dueAt = "2026-12-20T13:00:00Z") to "Didn't finish last time; tries again in 1 hour",
            base.copy(dueAt = "2026-12-20T15:00:00Z") to "Due in 3 hours",
            base to "Done",
        )
        for ((routine, label) in expected) assertEquals(label, routineStatus(routine, now).label)
    }

    @Test
    fun `the routines line names what the next pass runs`() {
        val data = HeadsDownRoutines(listOf(routine("a").copy(nextPass = true), routine("b")), maxRoutinesPerPass = 2)
        assertEquals("Next pass runs: a. Up to 2 per pass, most overdue first.", nextRoutinesLine(data))
        assertEquals("Nothing is due for the next pass. Up to 2 per pass, most overdue first.", nextRoutinesLine(data.copy(routines = emptyList())))
        assertNull(nextRoutinesLine(data.copy(maxRoutinesPerPass = 0)))
        assertEquals("a, b", routineConfigValue(Json.parseToJsonElement("""["a","b"]""")))
        assertEquals("a", routineConfigValue(Json.parseToJsonElement(""""a"""")))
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
    }

    @Test
    fun `the review stream is summed up`() {
        val stream = ReviewStream(1, listOf(ReviewSlot("a#1", "ready")), listOf(ReviewBacklogItem("a#2")))
        assertEquals("1 of 1 prepared · 1 in the backlog", reviewSummary(stream))
        assertEquals("1 of 0 prepared (a stack started past the limit) · 1 in the backlog", reviewSummary(stream.copy(maxReady = 0)))
        assertEquals("needs your go-ahead", reviewSlotLabel("needs-go-ahead"))
    }
}

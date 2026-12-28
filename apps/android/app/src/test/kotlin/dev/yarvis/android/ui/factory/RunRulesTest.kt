package dev.yarvis.android.ui.factory

import dev.yarvis.android.api.CoveredBehaviour
import dev.yarvis.android.api.CriteriaProblem
import dev.yarvis.android.api.CriteriaReview
import dev.yarvis.android.api.CriterionEvidence
import dev.yarvis.android.api.FactoryBreakdown
import dev.yarvis.android.api.FactoryEvent
import dev.yarvis.android.api.FactoryRunDetail
import dev.yarvis.android.api.FactoryRunMetrics
import dev.yarvis.android.api.FactoryStep
import dev.yarvis.android.api.PrFinding
import dev.yarvis.android.api.SeenBehaviour
import java.util.Locale
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class RunRulesTest {
    private val several = run().copy(
        gateAPassedBy = "user",
        tickets = listOf(
            ticket("t1", "api", criteria = listOf("a", "b")),
            ticket("t2", "web", status = "failed", criteria = listOf("c")),
        ),
    )

    @Test
    fun `criteria are numbered through from the first ticket`() {
        assertEquals(listOf("acme/api" to 1, "acme/web" to 3), criteriaGroups(several).map { it.name to it.start })
        assertEquals(2, criteriaBefore(several, several.tickets[1]))

        val one = run().copy(criteria = listOf("a"))
        assertEquals(listOf(CriteriaGroup(null, listOf("a"), 1)), criteriaGroups(one))
        assertEquals(0, criteriaBefore(one, ticket("t1")))
        assertTrue(hasCriteriaToShow(one))
        assertFalse(hasCriteriaToShow(run()))
        assertTrue(hasCriteriaToShow(run().copy(refineNotes = "Too thin")))
    }

    @Test
    fun `the criteria's heading says whose they are and what the planner thought`() {
        assertEquals("Acceptance criteria, as the planner wrote them:", criteriaHeading(run()))
        assertEquals(
            "Acceptance criteria, as the planner wrote them (it judged the ticket too big for one PR):",
            criteriaHeading(run().copy(refineVerdict = "too_big")),
        )
        assertEquals("Acceptance criteria, as you accepted them with the plan:", criteriaHeading(run().copy(criteriaAccepted = true)))
        assertNull(gateALabel(run()))
        assertEquals("Let through by the line after the checker passed them", gateALabel(run().copy(gateAPassedBy = "auto_after_checker")))
    }

    @Test
    fun `a ticket that was built again doesn't count towards the criteria's numbers`() {
        val rebuilt = several.copy(
            tickets = listOf(ticket("t0", "api", status = "failed", criteria = listOf("a", "b")).copy(replaced = true)) + several.tickets,
        )
        assertEquals(listOf("acme/api" to 1, "acme/web" to 3), criteriaGroups(rebuilt).map { it.name to it.start })
        assertEquals(2, criteriaBefore(rebuilt, rebuilt.tickets.last()))
    }

    @Test
    fun `tickets that share a repo keep their own criteria numbers`() {
        val split = run().copy(
            gateAPassedBy = "user",
            gateBPassedBy = "auto",
            breakdown = FactoryBreakdown(listOf("Old links still open")),
            tickets = listOf(
                ticket("t1", "api", criteria = listOf("a", "b")).copy(number = 1),
                ticket("t2", "api", criteria = listOf("c")).copy(number = 2),
            ),
        )
        assertEquals(listOf("acme/api ticket 1" to 1, "acme/api ticket 2" to 3), criteriaGroups(split).map { it.name to it.start })
        assertEquals(2, criteriaBefore(split, split.tickets[1]))
        assertEquals("Acceptance criteria, as the planner split them between tickets:", criteriaHeading(split))
        assertEquals("Split into tickets. Let through by the line", gateBLabel(split))
        assertEquals(listOf("Old links still open"), checksAfterMerge(split))
        assertEquals(emptyList<String>(), checksAfterMerge(split.copy(gateBPassedBy = null)))
        assertNull(gateBLabel(several))
    }

    @Test
    fun `reviews of the tickets and the merged code are worded for what they read`() {
        val tickets = CriteriaReview("c", subject = "breakdown", round = 2, verdict = "revise")
        assertEquals("Ticket check, round 2", reviewTitle(tickets))
        assertEquals("Ticket 1: not right — too big", evidenceLine(tickets, CriterionEvidence(1, false, "too big")))
        assertEquals(
            "The checker says (can't merge by itself, ticket 2):",
            problemLead(CriteriaProblem("untestable", 2, detail = "x"), "breakdown"),
        )

        val final = CriteriaReview("c", subject = "integration", round = 1, verdict = "pass", criteria = listOf("It works"))
        assertEquals("Final check, round 1", reviewTitle(final))
        assertEquals("Item 1: met (It works) — ran it", evidenceLine(final, CriterionEvidence(1, true, "ran it")))
        assertEquals("no problems in the merged code", outcome(final))
        assertEquals("it found problems in the merged code", outcome(final.copy(verdict = "revise")))
        assertEquals("checking", outcome(final.copy(verdict = null)))
        assertEquals(
            "The checker says (other, item 1, in acme/api):",
            problemLead(CriteriaProblem("other", 1, "acme/api", "x"), "integration"),
        )

        val criteria = CriteriaReview("c", round = 1)
        assertEquals("Criteria check, round 1", reviewTitle(criteria))
        assertEquals("Criterion 1: met — yes", evidenceLine(criteria, CriterionEvidence(1, true, "yes")))
        assertEquals("The checker's evidence, criterion by criterion:", evidenceHeading(criteria))
        assertEquals("Check, round 1", reviewTitle(criteria.copy(subject = "something_new")))
    }

    @Test
    fun `a ticket's title is the planner's unless the app wrote it`() {
        assertEquals("The planner calls it:", ticketTitleLead("Add the API"))
        assertNull(ticketTitleLead("Fix what the final check found"))
    }

    @Test
    fun `a failed ticket waits for gate B when the work was being split`() {
        val failed = several.tickets[1]
        val splitting = several.copy(steps = listOf(FactoryStep("s", kind = "breakdown", status = "failed")))
        assertFalse(canRetry(splitting, failed))
        assertTrue(canRetry(splitting.copy(gateBPassedBy = "user"), failed))
    }

    @Test
    fun `a failed ticket can be built again once the criteria passed`() {
        val failed = several.tickets[1]
        assertTrue(canRetry(several, failed))
        assertTrue(canRetry(several, failed.copy(status = "closed")))
        assertFalse(canRetry(several, several.tickets[0]))
        assertFalse(canRetry(several, failed.copy(replaced = true)))
        assertFalse(canRetry(several.copy(status = "cancelled"), failed))
        assertFalse(canRetry(several.copy(gateAPassedBy = null), failed))
    }

    @Test
    fun `reviews are labelled as the reviewer's words`() {
        assertEquals("The checker says (contradicts the ticket, criterion 2):", problemLead(CriteriaProblem("contradicts_ticket", 2, detail = "x")))
        assertEquals("The checker says (missing):", problemLead(CriteriaProblem("missing", detail = "x")))
        assertEquals(
            "The reviewer says (criterion not met, criterion 3, a.kt:4):",
            findingLead(PrFinding("unmet", 1, "a.kt:4", "x"), offset = 2),
        )
        assertEquals("The reviewer says (bug):", findingLead(PrFinding("bug", null, null, "x"), offset = 2))
        assertEquals("Criterion 3: not met — no test", criterionLine(3, met = false, evidence = "no test"))
        assertEquals("checking", outcome(CriteriaReview("c", round = 1)))
        assertEquals("the check failed", outcome(CriteriaReview("c", round = 1, error = "boom")))
        assertEquals("the reviewer asked for fixes", outcome(prReview(1)))
    }

    @Test
    fun `a step's summary is labelled only when a session wrote it`() {
        assertEquals("Build running", stepLine(FactoryStep("s", kind = "build", status = "running")))
        assertEquals(
            "Refine waiting on you (reported waiting for human): the planner says Which API?",
            stepLine(FactoryStep("s", kind = "refine", status = "waiting", outcome = "waiting_for_human", summary = "Which API?")),
        )
        assertEquals("Build done: the builder says Opened it", stepLine(FactoryStep("s", kind = "build", status = "done", outcome = "done", summary = "Opened it")))
        assertEquals("Build failed: Timed out", stepLine(FactoryStep("s", kind = "build", status = "failed", summary = "Timed out")))
        assertEquals("PR review done: Passed", stepLine(FactoryStep("s", kind = "pr_review", status = "done", outcome = "done", summary = "Passed")))
    }

    @Test
    fun `the timeline puts events, requests and answers in order`() {
        val answered = request("q1").copy(
            status = "answered",
            choice = "Yes",
            answer = "use v2",
            createdAt = "2026-12-13T10:01:00Z",
            answeredAt = "2026-12-13T10:03:00.5Z",
            answeredVia = "chat",
        )
        val detail = FactoryRunDetail(
            run = several.copy(tickets = several.tickets.mapIndexed { i, ticket -> ticket.copy(number = i + 1) }),
            events = listOf(
                FactoryEvent("e1", kind = "queued", createdAt = "2026-12-13T10:00:00Z"),
                FactoryEvent("e2", ticketId = "t2", kind = "building", createdAt = "2026-12-13T10:02:00.123Z"),
                FactoryEvent("e3", kind = "user_note", detail = "hi", createdAt = "2026-12-13T10:04:00Z"),
                FactoryEvent("e4", kind = "brand_new", createdAt = "2026-12-13T10:05:00Z"),
            ),
            requests = listOf(answered, request("q2").copy(status = "cancelled", createdAt = "2026-12-13T10:06:00Z")),
            unreadNoteIds = listOf("e3"),
        )

        val entries = timeline(detail)

        assertEquals(
            listOf(
                "Queued", "Asked you: Title q1", "web ticket 2: Build started", "You answered (through the assistant): Title q1",
                "You left a note", "brand new", "Asked you: Title q2",
            ),
            entries.map { it.text },
        )
        assertEquals("Yes — use v2", entries[3].detail)
        assertEquals(listOf("e:e3"), entries.filter { it.undelivered }.map { it.key })
        assertEquals(emptyList<Any>(), openRequests(detail))
    }

    @Test
    fun `a ticket's own requests leave the run's section only when there are several repos`() {
        assertTrue(isForWholeRun(several, null))
        assertFalse(isForWholeRun(several, "t1"))
        assertTrue(isForWholeRun(run().copy(tickets = listOf(ticket("t1"))), "t1"))
    }

    @Test
    fun `metrics say what wasn't recorded`() {
        assertEquals(listOf("42s", "7m", "2h 5m", "1h 0m"), listOf(42L, 400L, 7500L, 3599L).map(::formatDuration))

        val rows = metricRows(FactoryRunMetrics(inputTokens = 12_000, outputTokens = 5, buildSeconds = 90), Locale.US).toMap()
        assertEquals("12,000 / 5 / 0 / 0", rows["Tokens (in / out / cache read / cache write)"])
        assertEquals("2m", rows["Build time"])
        assertEquals("not recorded", rows["CI fix rounds"])
        assertEquals("0", rows["PR reviewer fix rounds"])
        assertEquals("not recorded", metricRows(FactoryRunMetrics(outputTokens = 5)).toMap()["Tokens (in / out / cache read / cache write)"])
        assertTrue(metricsFootnote(FactoryRunMetrics(transcripts = 1)).startsWith("Read from 1 Claude Code transcript. "))
        assertTrue(metricsFootnote(FactoryRunMetrics(transcripts = 2)).startsWith("Read from 2 Claude Code transcripts. "))
    }

    @Test
    fun `a note says whether a session has it`() {
        assertEquals("Sent to the running session, and saved on the run.", noteOutcome(delivered = true))
        assertTrue(noteOutcome(delivered = false).startsWith("Saved on the run."))
    }

    @Test
    fun `a review says its cost, and what asked for each change`() {
        val review = prReview(1).copy(
            costUsd = 1.234,
            uncovered = listOf(SeenBehaviour("logs more", "a.kt", 3, minor = true), SeenBehaviour("drops a table", "b.kt")),
            covered = listOf(
                CoveredBehaviour("adds a page", "c.kt", quote = "Add a page."),
                CoveredBehaviour("sorts it", "c.kt", 9, criteria = listOf(1, 2)),
            ),
        )
        assertEquals(" · $1.23", reviewCost(review))
        assertEquals("", reviewCost(prReview(1)))
        assertEquals(listOf("logs more (a.kt:3)"), minorExtras(review))
        assertEquals(listOf("adds a page (c.kt): “Add a page.”", "sorts it (c.kt:9): criterion 4, 5"), askedFor(review, offset = 3))
        assertEquals("1 minor change nobody asked for", minorExtrasLabel(1))
        assertEquals("2 changes matched to what asked for them", askedForLabel(2))
    }

    @Test
    fun `a problem can be reported with merged tickets that still stand`() {
        val tickets = listOf(ticket("t1", status = "merged").copy(replaced = true), ticket("t2", status = "merged"), ticket("t3"))
        assertEquals(listOf("t2"), mergedTickets(run().copy(tickets = tickets)).map { it.id })
    }
}

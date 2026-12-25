package dev.yarvis.android.ui.factory

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class BoardRulesTest {
    private val pausedAt = "2026-12-13T10:00:00Z"

    @Test
    fun `each run sits under its stage and says what it waits on`() {
        val cases = listOf(
            Triple(run(status = "queued"), FactoryColumn.Queued, "Waiting for a slot"),
            Triple(run(status = "queued").copy(awaitingConfirm = true), FactoryColumn.Queued, "Waiting for you to start"),
            Triple(run(stage = "refine"), FactoryColumn.Refine, "Planner writing criteria"),
            Triple(run(stage = "criteria_review"), FactoryColumn.CriteriaReview, "Checker reviewing criteria"),
            Triple(run(stage = "gate_a"), FactoryColumn.GateA, "Gate A"),
            Triple(run(stage = "breakdown"), FactoryColumn.Breakdown, "Planner splitting the work"),
            Triple(run(stage = "breakdown_review"), FactoryColumn.Breakdown, "Checker reviewing tickets"),
            Triple(run(stage = "gate_b"), FactoryColumn.GateB, "Gate B"),
            Triple(run(stage = "integration"), FactoryColumn.Integration, "Checker reading the merged code"),
            Triple(run(stage = "gate_c"), FactoryColumn.GateC, "Gate C"),
            Triple(run(stage = "something_new"), FactoryColumn.Building, "Builder working"),
            Triple(run(stage = "build_queued"), FactoryColumn.Building, "Starting the build"),
            Triple(run(stage = "build"), FactoryColumn.Building, "Builder working"),
            Triple(run(), FactoryColumn.Building, "Builder working"),
            Triple(run(stage = "build").copy(prReviews = listOf(prReview(1), prReview(2))), FactoryColumn.Fixing, "Builder fixing, round 2"),
            Triple(run(stage = "pr_review").copy(prReviews = listOf(prReview(1))), FactoryColumn.PrReview, "Reviewer reading the PR"),
            Triple(run(status = "pr_open"), FactoryColumn.Shipping, "Shipping"),
            Triple(run(status = "pr_open").copy(shipStage = "ci"), FactoryColumn.Shipping, "Ship stream: CI"),
            Triple(run(status = "merged"), FactoryColumn.Finished, "Merged"),
            Triple(run(status = "closed"), FactoryColumn.Finished, "PR closed"),
            Triple(run(status = "handed_off"), FactoryColumn.Finished, "Handed to you"),
            Triple(run(status = "failed"), FactoryColumn.Finished, "Failed"),
            Triple(run(status = "cancelled"), FactoryColumn.Finished, "Cancelled"),
            Triple(run(status = "pr_open").copy(pausedAt = pausedAt), FactoryColumn.Shipping, "Run paused"),
            Triple(run(status = "merged").copy(pausedAt = pausedAt), FactoryColumn.Finished, "Merged"),
        )
        for ((run, column, waiting) in cases) {
            assertEquals(waiting, column, columnOf(run))
            assertEquals(waiting, waitingOn(run, emptyList()))
        }
    }

    @Test
    fun `an open request names the user first`() {
        val gate = request("g", purpose = "gate", kind = "gate")
        val question = request("q")
        val run = run(stage = "build")

        assertEquals("Question: you (+1 more)", waitingOn(run, listOf(question, gate)))
        assertEquals("Run paused · Gate A: you", waitingOn(run.copy(pausedAt = pausedAt), listOf(gate)))
        assertEquals("Request: you", waitingOn(run, listOf(request(purpose = "something_new"))))
    }

    @Test
    fun `an app run with an open PR says what the merge waits on`() {
        val app = run(status = "pr_open").copy(githubIdentity = "app", shipStage = "ci")
        assertEquals("Waiting for your approval", statusLabel(app))
        assertEquals("Approved, marking ready", statusLabel(app.copy(approvalReviewId = 9)))
        val merging = app.copy(approvalReviewId = 9, prReadyAt = pausedAt)
        assertEquals("Approved, merging once CI passes", statusLabel(merging))
        assertEquals("CI failed", statusLabel(merging.copy(openRequestPurpose = "app_checks_failed")))
        assertEquals("PR closed on GitHub", waitingOn(merging.copy(openRequestPurpose = "pr_closed"), emptyList()))
        assertEquals("Shipping (Watch deploy)", statusLabel(app.copy(githubIdentity = "user", shipStage = "monitor_deploy")))
        assertEquals("Criteria to approve", statusLabel(run(stage = "gate_a")))
    }

    @Test
    fun `a ticket's label follows its own state`() {
        assertEquals("Waiting for the plan",ticketLabel(ticket("a", status = "waiting")))
        assertEquals("Reviewing the PR", ticketLabel(ticket("a", status = "pr_review")))
        assertEquals("Shipping (CI)", ticketLabel(ticket("a", status = "pr_open").copy(shipStage = "ci")))
        val app = ticket("a", status = "pr_open").copy(githubIdentity = "app", approved = true, markedReady = true)
        assertEquals("Approved, merging once CI passes", ticketLabel(app))
        assertEquals("CI failed", ticketLabel(app, listOf(request(purpose = "app_checks_failed"))))
        assertEquals("Failed, replaced", ticketLabel(ticket("a", status = "failed").copy(replaced = true)))
        assertEquals("PR closed, replaced", ticketLabel(ticket("a", status = "closed").copy(replaced = true)))
        assertEquals(FactoryTone.Working, tone(ticket("a", status = "build_queued")))
        assertEquals(FactoryTone.Bad, tone(ticket("a", status = "failed")))
    }

    @Test
    fun `a queued ticket names the tickets it waits for until they end`() {
        val first = ticket("t1", "api").copy(number = 1)
        val merged = ticket("t2", "api", status = "merged").copy(number = 2)
        val waiting = ticket("t3", "api", status = "build_queued").copy(number = 3, dependsOn = listOf(1, 2))

        assertEquals("Waiting for ticket 1 to merge", ticketLabel(waiting, tickets = listOf(first, merged, waiting)))
        assertEquals("Waiting to build", ticketLabel(waiting, tickets = listOf(first.copy(replaced = true), merged, waiting)))
        assertEquals("Starting build", ticketLabel(ticket("t4", status = "build_queued")))

        val run = run(stage = "build_queued").copy(tickets = listOf(first, merged, waiting))
        assertEquals("Tickets waiting for others to merge", waitingOn(run, emptyList()))
        assertEquals("Starting the build", waitingOn(run.copy(tickets = listOf(merged, waiting)), emptyList()))
    }

    @Test
    fun `tickets that share a repo are told apart by number`() {
        val split = run(id = "1a2b3c4d-5e6f").copy(
            tickets = listOf(ticket("t1", "api").copy(number = 1), ticket("t2", "api").copy(number = 2)),
        )
        assertEquals(listOf("acme/api ticket 1", "acme/api ticket 2"), split.tickets.map(::ticketName))
        assertEquals("widget#7", ticketRef(split))
        assertEquals("acme/widget#7", fullTicketRef(split))
        assertEquals("acme/api description 1a2b3c4d", fullTicketRef(split.copy(sourceKind = "description")))
    }

    @Test
    fun `a run in several repos is in a fix round only when every build is`() {
        val run = run(stage = "build").copy(
            shipStage = "ci",
            tickets = listOf(ticket("a"), ticket("b"), ticket("c", status = "pr_open")),
            prReviews = listOf(prReview(1, "a"), prReview(3, "c")),
        )
        assertEquals(FactoryColumn.Building, columnOf(run))

        val fixing = run.copy(prReviews = run.prReviews + prReview(2, "b"))
        assertEquals(FactoryColumn.Fixing, columnOf(fixing))
        assertEquals("Builder fixing, round 2", waitingOn(fixing, emptyList()))
        assertEquals("Shipping", waitingOn(run.copy(status = "pr_open"), emptyList()))
    }

    @Test
    fun `a ticket is named by its issue, its short id, or its repos`() {
        val issue = run(id = "1a2b3c4d-5e6f")
        val description = issue.copy(sourceKind = "description", sourceNumber = null)
        val replaced = ticket("old").copy(replaced = true)
        val several = description.copy(tickets = listOf(replaced, ticket("api"), ticket("web")))

        assertEquals("widget#7", ticketRef(issue))
        assertEquals("widget description 1a2b3c4d", ticketRef(description))
        assertEquals("widget#7", ticketRef(issue.copy(tickets = listOf(replaced, ticket("widget")))))
        assertEquals("api + web description 1a2b3c4d", ticketRef(several))
        assertEquals("acme/widget#7", fullTicketRef(issue))
        assertEquals("acme/api + acme/web description 1a2b3c4d", fullTicketRef(several))
    }

    @Test
    fun `lanes keep Settings' order, skip empty lines and keep a deleted line's runs`() {
        val lanes = boardLanes(
            listOf(run("1"), run("2", lineId = "gone", lineName = "Old line"), run("3", lineId = "a"), run("4", lineId = null, lineName = null)),
            listOf(line("a"), line("b"), line("main")),
        )
        assertEquals(
            listOf("A" to listOf("3"), "Main" to listOf("1"), "Old line" to listOf("2"), "No line" to listOf("4")),
            lanes.map { lane -> lane.name to lane.runs.map { it.id } },
        )
    }

    @Test
    fun `a lane shows only the columns that hold a run, in board order`() {
        val lane = FactoryLane("main", "Main", listOf(run("1", status = "failed"), run("2", status = "queued"), run("3", status = "merged")))

        assertEquals(
            listOf(FactoryColumn.Queued to listOf("2"), FactoryColumn.Finished to listOf("1", "3")),
            lane.columns.map { (column, runs) -> column to runs.map { it.id } },
        )
    }

    @Test
    fun `a queued run moves only among runs of its priority`() {
        val runs = listOf(
            run("high", status = "queued").copy(priority = 2),
            run("a", status = "queued"),
            run("building"),
            run("b", status = "queued"),
        )
        assertEquals(QueueMoves(up = false, down = false), queueMoves(runs[0], runs))
        assertEquals(QueueMoves(up = false, down = true), queueMoves(runs[1], runs))
        assertNull(queueMoves(runs[2], runs))
        assertEquals(QueueMoves(up = true, down = false), queueMoves(runs[3], runs))
    }

    @Test
    fun `the counts flag what is past its limit`() {
        val runs = listOf(run("1"), run("2"), run("3", status = "pr_open"), run("4", stage = "integration"), run("5", stage = "gate_c"))
        val lines = listOf(line("main", mode = "warn"), line("other", limit = 2))

        assertEquals(
            listOf(InFlightCount("2 building (warning past 1)", true), InFlightCount("Main: 2/1 (warn)", true), InFlightCount("Other: 0/2", false)),
            inFlightCounts(runs, lines, warningAt = 1),
        )
        assertEquals(InFlightCount("2 building", false), inFlightCounts(runs, emptyList(), warningAt = null).single())
    }

    @Test
    fun `a shipping run can only be resumed`() {
        assertTrue(canPauseOrResume(run(status = "queued")))
        assertTrue(canPauseOrResume(run()))
        assertFalse(canPauseOrResume(run(status = "pr_open")))
        assertTrue(canPauseOrResume(run(status = "pr_open").copy(pausedAt = pausedAt)))
        assertFalse(canPauseOrResume(run(status = "failed").copy(pausedAt = pausedAt)))
    }

    @Test
    fun `a PR whose number isn't known yet is just a PR`() {
        assertEquals("PR #4", prLabel(4))
        assertEquals("PR", prLabel(null))
    }

    @Test
    fun `the time limit is 5 minutes to a day`() {
        assertEquals(120, parseTimeLimit(" 120 "))
        assertEquals(1440, parseTimeLimit("1440"))
        for (bad in listOf("4", "1441", "", "2h")) assertNull(bad, parseTimeLimit(bad))
    }
}

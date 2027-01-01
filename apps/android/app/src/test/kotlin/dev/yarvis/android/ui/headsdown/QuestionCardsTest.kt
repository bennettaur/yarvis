package dev.yarvis.android.ui.headsdown

import dev.yarvis.android.api.DecisionReview
import dev.yarvis.android.api.HeadsDownPassModel
import dev.yarvis.android.api.HeadsDownStatus
import dev.yarvis.android.api.SeenTool
import dev.yarvis.android.api.YarvisJson
import dev.yarvis.android.item
import dev.yarvis.android.ui.tools.PromptTool
import java.time.Instant
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class QuestionCardsTest {
    private val args = YarvisJson.parseToJsonElement("""{"workspaceId":"W1","instruction":"Merge it"}""")
    private val names = mapOf("w1" to "api")
    private val approval = question("q1", kind = "approval").copy(situation = "CI is green", toolArgs = args)
    private val review = MergeReview("q1", listOf(PrFeedback("acme/api", 7, threads = emptyList(), changesRequestedBy = emptyList())))

    @Test
    fun `a held merge that couldn't be checked still says what it would do`() {
        val unchecked = MergeReview("q1", prs = emptyList(), unchecked = "rate limit")

        val held = approval.copy(action = "merge_pr")
        val content = questionCardContent(held, unchecked, names)

        assertEquals("Heads down wants to merge a PR it couldn't check for feedback", content.label)
        assertEquals("Question q1", content.question)
        assertEquals("CI is green", content.situation)
        assertEquals("It would call merge_pr with:", content.call)
        assertEquals(args, content.arguments)
        assertEquals(unchecked, content.review)
        assertTrue(content.canApprove)
        assertEquals("It would call merge_pr with no arguments.", questionCardContent(held.copy(toolArgs = null), unchecked, names).call)
    }

    @Test
    fun `a merge that names neither its PR nor its tool can't be approved`() {
        val unnamed = questionCardContent(approval, MergeReview("q1", prs = emptyList(), unchecked = "rate limit"), names)

        assertEquals("It doesn't say which tool it would call.", unnamed.call)
        assertFalse(unnamed.canApprove)
        assertTrue(questionCardContent(approval, review, names).canApprove)
        assertTrue(questionCardContent(approval, null, names).canApprove)
    }

    @Test
    fun `a held instruction names the workspace it goes to`() {
        val held = review.copy(instruction = "Merge it")
        assertEquals("api", questionCardContent(approval, held, names).workspace)
        assertNull(questionCardContent(approval, held, emptyMap()).workspace)
    }

    @Test
    fun `an approval and a held merge show what the decision model made of the call`() {
        val judged = approval.copy(decisionReview = DecisionReview("ask", "You didn't ask for a merge."))
        val said = "The decision model would leave this to you: You didn't ask for a merge."

        assertEquals(said, questionCardContent(judged, null, names).decision)
        assertEquals(said, questionCardContent(judged, review, names).decision)
        assertNull(questionCardContent(approval, null, names).decision)
    }

    @Test
    fun `an approval shows its call, and a question shows none`() {
        val shown = questionCardContent(approval, null, names)
        assertEquals("Approval", shown.label)
        assertEquals(args, shown.arguments)

        val asked = questionCardContent(approval.copy(kind = "question", situation = ""), null, names)
        assertEquals("Question", asked.label)
        assertNull(asked.arguments)
        assertNull(asked.situation)
    }

    @Test
    fun `anything that changes or moves a card counts as a change, and typing doesn't`() {
        val merge = item("a1", 1) to MergeAnnouncement("acme/api", 7, risk = "low")
        val page = HeadsDownPage(status = HeadsDownStatus(run = run()), questions = listOf(approval), streams = listOf(stream("s1"), stream("s2")))
        fun shown(
            page: HeadsDownPage,
            review: MergeReview? = this.review,
            merge: MergeAnnouncement = MergeAnnouncement("acme/api", 7, risk = "low"),
            working: Boolean = false,
        ) = cardsShown(page, page.questions, listOfNotNull(review).associateBy { it.questionId }, listOf(item("a1", 1) to merge), working)
        val before = shown(page)

        val changes = mapOf(
            "no review" to shown(page, review = null),
            "another review" to shown(page, review = review.copy(unchecked = "rate limit")),
            "another merge" to shown(page, merge = merge.second.copy(risk = "high")),
            "question reworded" to shown(page.copy(questions = listOf(approval.copy(question = "Other")))),
            "no status" to shown(page.copy(status = null)),
            "stopped" to shown(page.copy(status = HeadsDownStatus(run = null))),
            "paused" to shown(page.copy(status = HeadsDownStatus(run = run(pausedAt = "x")))),
            "tool found to be high risk" to shown(page.copy(promptTools = mapOf(SeenTool("mcp:slack:send", "h1") to PromptTool(loaded = true)))),
            "pass started" to shown(page, working = true),
            "daily limit reached" to shown(page.copy(status = HeadsDownStatus(run = run(), passesToday = 2, maxPassesPerDay = 2))),
            "another model" to shown(page.copy(status = HeadsDownStatus(run = run(), model = HeadsDownPassModel("anthropic", "opus", "saved")))),
            "load error" to shown(page.copy(loadError = "timeout")),
            "card error" to shown(page.copy(actionErrors = mapOf(ActionKey.question("q1") to "timeout"))),
            "names loaded" to shown(page.copy(workspaceNames = names)),
        )
        for ((change, after) in changes) assertNotEquals(change, before, after)
        val seen = SeenTool("mcp:slack:send", "h1")
        assertEquals(
            shown(page.copy(promptTools = mapOf(seen to PromptTool()))),
            shown(page.copy(promptTools = mapOf(seen to PromptTool(busy = true)))),
        )
        assertEquals(before, shown(page.copy(drafts = mapOf(ActionKey.question("q1") to "Wait"), refreshing = true)))
    }

    @Test
    fun `streams that swap places or move down count as a change`() {
        val page = HeadsDownPage(streams = listOf(stream("s1"), stream("s2")))
        val now = Instant.parse("2026-12-20T12:00:00Z")
        fun shown(page: HeadsDownPage, at: Instant = now) = streamsShown(cardsShown(page, page.questions, emptyMap(), emptyList(), working = false), page, at)
        fun commenting(text: String) = page.copy(drafts = mapOf(ActionKey.comment("s1") to text))
        val asleep = page.copy(streams = listOf(stream("s1").copy(wakeAt = "2026-12-20T13:00:00Z")))

        assertEquals(shown(commenting("")), shown(commenting("Hi")))
        assertNotEquals("comment box opened", shown(page), shown(commenting("")))
        assertNotEquals("Not before line gone", shown(asleep), shown(asleep, at = now.plusSeconds(3600)))
        assertNotEquals(shown(page), shown(page.copy(streams = page.streams!!.reversed())))
        assertNotEquals(shown(page), shown(page.copy(questions = listOf(approval))))
        assertNotEquals(shown(page), shown(page.copy(autoApprovals = listOf(question("q9")))))
    }

    @Test
    fun `marking a PR safe to ship names the PR and the commit, and links to it`() {
        val ship = shipOf("acme/api", 12)
        assertEquals(
            "Mark acme/api#12 safe to ship at abc1234?\n\nLets heads-down mode merge this commit and tell its workspace's session to deploy it, without asking. A deploy through an MCP tool can still ask.",
            safeToShipQuestion(ship, "abc1234def"),
        )
        assertEquals("https://github.com/acme/api/pull/12/commits/abc1234def", prCommitUrl(ship, "abc1234def"))
        assertEquals(
            "https://dev.azure.com/acme/shop/_git/api/commit/abc1234def",
            prCommitUrl(ship.copy(url = "https://dev.azure.com/acme/shop/_git/api/pullrequest/12"), "abc1234def"),
        )
        assertNull(prCommitUrl(ship, "../../evil"))
        assertNull(prCommitUrl(ship, ""))
    }
}

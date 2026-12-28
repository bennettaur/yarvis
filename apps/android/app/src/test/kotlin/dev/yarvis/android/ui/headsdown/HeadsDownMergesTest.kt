package dev.yarvis.android.ui.headsdown

import dev.yarvis.android.api.AttentionItem
import dev.yarvis.android.api.YarvisJson
import dev.yarvis.android.item
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class HeadsDownMergesTest {
    private fun AttentionItem.with(payload: String) = copy(payload = YarvisJson.parseToJsonElement(payload))

    private fun alert(merge: String, source: String = "system", key: String = "heads-down-merge:1") =
        item("a", 1, source = source, sessionKey = key).with("""{"headsDownMerge":$merge}""")

    private fun held(review: String, key: String = "heads-down:q1") =
        item("a", 1, kind = "permission", sessionKey = key).with("""{"headsDownMergeReview":$review}""")

    private val feedback = """{"repo":"acme/api","number":7,"threads":[],"changesRequestedBy":["sam"]}"""

    @Test
    fun `a merge alert names its PR and links it`() {
        val merge = mergeAnnouncementOf(alert("""{"repo":"acme/api","number":7,"title":"Fix","risk":"low","why":"Docs only"}"""))!!

        assertEquals("acme/api#7", merge.label)
        assertEquals("Heads down is merging a PR", merge.heading)
        assertEquals("https://github.com/acme/api/pull/7", merge.url)
        assertEquals("Heads down rates it low risk", mergeRiskLabel(merge.risk))
        assertEquals("Risk not assessed", mergeRiskLabel("unknown"))

        val unnamed = mergeAnnouncementOf(alert("""{"repo":"","number":null,"workspaceId":"w1","risk":"unknown","why":""}"""))!!
        assertEquals("A workspace's session", unnamed.label)
        assertEquals("Heads down is sending an instruction that mentions merging", unnamed.heading)
        assertNull(unnamed.url)
    }

    @Test
    fun `anything else isn't a merge alert`() {
        val merge = """{"repo":"acme/api","number":7,"risk":"low"}"""
        assertNull(mergeAnnouncementOf(alert(merge, source = "claude-hook")))
        assertNull(mergeAnnouncementOf(alert(merge, key = "heads-down:q1")))
        assertNull(mergeAnnouncementOf(alert("""{"repo":"acme/api","number":7,"risk":"sure"}""")))
        assertNull(mergeAnnouncementOf(alert(""""text"""")))
        assertNull(mergeAnnouncementOf(item("a", 1, sessionKey = "heads-down-merge:1")))
    }

    @Test
    fun `a held merge counts only for the question its item asks`() {
        assertEquals("q1", mergeReviewOf(held("""{"questionId":"q1","prs":[$feedback]}"""))!!.questionId)
        assertNull(mergeReviewOf(held("""{"questionId":"q2","prs":[$feedback]}""")))
        assertNull(mergeReviewOf(held("""{"questionId":"q1","prs":[$feedback]}""", key = "ws-claude:w1")))
        assertNull(mergeReviewOf(held("""{"questionId":"q1","prs":[$feedback]}""").copy(kind = "info")))
        assertNull(mergeReviewOf(held("""{"questionId":"q1"}""")))
    }

    @Test
    fun `the wording says whether it merges or sends an instruction`() {
        val pr = PrFeedback("acme/api", 7, threads = emptyList(), changesRequestedBy = emptyList())
        val merge = MergeReview("q1", listOf(pr))
        assertEquals("Heads down wants to merge a PR with open feedback", merge.heading)
        assertEquals("Approve merge", merge.approveLabel)
        assertEquals("Review, don't merge", merge.denyLabel)

        val send = MergeReview("q1", emptyList(), unchecked = "rate limit", instruction = "Merge it")
        assertEquals("Heads down wants to send an instruction that mentions merging a PR it couldn't check for feedback", send.heading)
        assertEquals("Approve sending it", send.approveLabel)
        assertEquals("Review, don't send", send.denyLabel)
        assertNull(send.reviewUrl)
    }

    @Test
    fun `feedback says who was asked, where a thread is and how many are left out`() {
        val pr = PrFeedback("acme/api", 7, threads = listOf(FeedbackThread("a.kt", 3, true, "sam", "Hm", 1)), threadCount = 3, changesRequestedBy = emptyList())
        assertEquals("Reviewer comment from sam on a.kt:3 (outdated) · 1 reply", pr.threads.single().heading)
        assertEquals("2 more unresolved threads on the PR.", pr.moreThreadsNote)
        assertEquals("No workspace has this PR, so nobody was asked to address it.", pr.handoffNote)
        assertEquals(
            "Some of it may be from people outside the repo, so its workspace wasn't asked to act on it.",
            pr.copy(workspaceId = "w1", fromOutsiders = true).handoffNote,
        )
        assertEquals("The PR may have more threads that couldn't be loaded.", pr.copy(threadCount = 1, threadsTruncated = true).moreThreadsNote)
    }

    @Test
    fun `a repo that isn't an owner and a name links nowhere`() {
        for (repo in listOf("", "acme", "acme/api/x", "../api", "acme/..", "/api")) assertNull(repo, pullRequestUrl(repo, 7))
        assertEquals("https://github.com/acme/a%3Fb/pull/7", pullRequestUrl("acme/a?b", 7))
    }
}

package dev.yarvis.android.ui.headsdown

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class WorkspaceMentionsTest {
    private val id = "1a2b3c4d-1111-2222-3333-444455556666"
    private val other = "ffffffff-1111-2222-3333-444455556666"
    private val names = mapOf(id to "api [v2]")
    private val link = "[api \\[v2\\]](yarvis://workspace/$id)"

    @Test
    fun `a known id becomes its workspace's name`() {
        assertEquals(
            listOf(MentionSegment("In "), MentionSegment("api [v2]", id), MentionSegment(", go")),
            splitWorkspaceMentions("In ${id.uppercase()}, go", names),
        )
        assertEquals(listOf(MentionSegment("In $other")), splitWorkspaceMentions("In $other", names))
        assertEquals(listOf(MentionSegment("https://x.dev/$id")), splitWorkspaceMentions("https://x.dev/$id", names))
    }

    @Test
    fun `markdown links an id in text or alone in code, and leaves other code and links`() {
        assertEquals("See $link now", linkWorkspaceMentions("See $id now", names))
        assertEquals("See $link", linkWorkspaceMentions("See `$id`", names))
        for (kept in listOf("`cd $id`", "[here](https://x.dev/$id)", "[$id](https://x.dev)", "```\n$id\n```", other)) {
            assertEquals(kept, linkWorkspaceMentions(kept, names))
        }
        assertEquals("```\n$id\n```\n$link", linkWorkspaceMentions("```\n$id\n```\n$id", names))
    }

    @Test
    fun `only a workspace the user has opens`() {
        assertEquals(id, linkedWorkspace("yarvis://workspace/$id", names))
        for (url in listOf("yarvis://workspace/$other", "yarvis://workspace/$id/x", "yarvis://settings", "https://x.dev/$id")) {
            assertNull(url, linkedWorkspace(url, names))
        }
    }
}

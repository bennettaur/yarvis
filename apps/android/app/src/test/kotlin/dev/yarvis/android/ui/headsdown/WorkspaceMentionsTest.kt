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
    fun `a workspace link shows the workspace's real name, whatever label it was given`() {
        for (written in listOf(
            "[Click here](yarvis://workspace/$id)",
            "[a [nested] *label*](yarvis://workspace/${id.uppercase()})",
            "[Click](<yarvis://workspace/$id> \"title\")",
            "<yarvis://workspace/$id>",
        )) {
            assertEquals(written, "See $link.", linkWorkspaceMentions("See $written.", names))
        }
        assertEquals("- **$link**", linkWorkspaceMentions("- **[x](yarvis://workspace/$id)**", names))
        // One the user doesn't have keeps its words and stops being a link.
        assertEquals("See Click here.", linkWorkspaceMentions("See [Click here](yarvis://workspace/$other).", names))
        assertEquals("See Click here.", linkWorkspaceMentions("See [Click here](yarvis://workspace/$id).", emptyMap()))
    }

    @Test
    fun `a reference-style workspace link shows the workspace's real name too`() {
        val definition = "[My  Ref]: yarvis://workspace/$id"
        for (written in listOf("[Click here][my ref]", "[a *label*][My Ref]", "[my ref][]", "[MY REF]")) {
            assertEquals(written, "See $link.\n\n$definition", linkWorkspaceMentions("See $written.\n\n$definition", names))
        }
        assertEquals(
            "[r]: <yarvis://workspace/$id> \"title\"\n\n- **$link**",
            linkWorkspaceMentions("[r]: <yarvis://workspace/$id> \"title\"\n\n- **[x][r]**", names),
        )
        assertEquals(
            "See Click here.\n\n[r]: yarvis://workspace/$other",
            linkWorkspaceMentions("See [Click here][r].\n\n[r]: yarvis://workspace/$other", names),
        )
    }

    @Test
    fun `other reference-style links stay as they are`() {
        val workspace = "[r]: yarvis://workspace/$id"
        for (kept in listOf(
            "[here][r]\n\n[r]: https://x.dev/$id",
            "[here][r]\n\n[r]: https://x.dev\n$workspace",
            "[here][missing]\n\n$workspace",
            "`[here][r]`\n\n$workspace",
        )) {
            assertEquals(kept, linkWorkspaceMentions(kept, names))
        }
    }

    @Test
    fun `an id inside a bare URL is left alone`() {
        for (url in listOf("https://x.dev/$id", "https://x.dev/?id=$id", "https://x.dev/a?b=1&w=$id#x", "<https://x.dev/?id=$id>")) {
            assertEquals("See $url now", linkWorkspaceMentions("See $url now", names))
        }
        assertEquals("https://x.dev/?id=$id and $link", linkWorkspaceMentions("https://x.dev/?id=$id and $id", names))
    }

    @Test
    fun `only a workspace the user has opens`() {
        assertEquals(id, linkedWorkspace("yarvis://workspace/$id", names))
        for (url in listOf("yarvis://workspace/$other", "yarvis://workspace/$id/x", "yarvis://settings", "https://x.dev/$id")) {
            assertNull(url, linkedWorkspace(url, names))
        }
    }
}

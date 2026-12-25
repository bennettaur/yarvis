package dev.yarvis.android.ui.headsdown

import com.mikepenz.markdown.utils.getUnescapedTextInNode
import org.intellij.markdown.MarkdownElementTypes
import org.intellij.markdown.ast.ASTNode
import org.intellij.markdown.ast.findChildOfType
import org.intellij.markdown.ast.getTextInNode
import org.intellij.markdown.flavours.gfm.GFMFlavourDescriptor
import org.intellij.markdown.parser.MarkdownParser
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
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

    /** The text of every link in what the page shows for [written] that opens a workspace, found as the renderer does. */
    private fun workspaceLinkTexts(written: String): List<String> {
        val shown = linkWorkspaceMentions(written, names) ?: error("shown without markdown: $written")
        val references = referenceLinks(written)
        // The renderer hands its handler every link it meets.
        references.store("[r]", "yarvis://workspace/$id")
        val texts = mutableListOf<String>()
        fun visit(node: ASTNode) {
            val target = node.findChildOfType(MarkdownElementTypes.LINK_DESTINATION)?.getUnescapedTextInNode(shown)
                ?: node.findChildOfType(MarkdownElementTypes.LINK_LABEL)?.let { references.find(it.getUnescapedTextInNode(shown)) }
            if (node.type != MarkdownElementTypes.LINK_DEFINITION && target != null && linkedWorkspace(target, names) != null) {
                texts += node.findChildOfType(MarkdownElementTypes.LINK_TEXT)!!.getTextInNode(shown).toString()
            }
            node.children.forEach(::visit)
        }
        visit(MarkdownParser(GFMFlavourDescriptor()).buildMarkdownTreeFromString(shown))
        return texts
    }

    @Test
    fun `no link opens a workspace under a label the text chose`() {
        val own = "yarvis://workspace/$id"
        val name = "[api \\[v2\\]]"
        for ((written, expected) in listOf(
            // The first definition counts, in either order.
            "[Label][r]\n\n[r]: https://x.dev\n[r]: $own" to 0,
            "[Label][r]\n\n[r]: $own\n[r]: https://x.dev" to 1,
            // Near-duplicates.
            "[Label][a b]\n\n[a  b]: https://x.dev\n[A B]: $own" to 0,
            "[Label][a  b]\n\n[A B]: $own\n[a  b]: https://x.dev" to 1,
            "[Label][r!]\n\n[r\\!]: $own" to 1,
            // Definitions inside other blocks.
            "[Label][r]\n\n> [r]: $own" to 1,
            "[Label][r]\n\n- [r]: $own" to 1,
            "[Label][r]\n\n> [r]: https://x.dev\n\n[r]: $own" to 0,
            // An inline link is not a definition.
            "[Label][r] and [r]($own)" to 1,
            "[Label][api \\[v2\\]] and $id" to 1,
            // Escaped targets and ids.
            "[Label](yarvis\\://workspace/$id)" to 1,
            "[Label](<yarvis\\://workspace/$id>)" to 1,
            "[Label](yarvis&#58;//workspace/$id)" to 1,
            "[Label](yarvis://workspace/${id.replace("-", "\\-")})" to 1,
            "[Label][r]\n\n[r]: yarvis\\://workspace/$id" to 1,
            "[r]\n\n[r]: <yarvis&colon;//workspace/$id>" to 1,
            // Links inside another link's text.
            "[a [Label]($own)][r]\n\n[r]: https://x.dev" to 1,
            "[a [Label]($own)][missing]" to 1,
            "[**[Label]($own)** and **[Label]($own)**][missing]" to 2,
            "[a [Label][r]](https://x.dev)\n\n[r]: $own" to 0,
            "[a [Label]($own)][r]\n\n[r]: yarvis://workspace/$other" to 0,
            "[[Label]](yarvis://workspace/$other)($own)" to 0,
            // The words left of an unknown workspace's link are only words.
            "[Label][($own)](yarvis://workspace/$other)" to 0,
            "[~~~](yarvis://workspace/$other)\n\n~~~\n[Label]($own)\n~~~" to 0,
            "[- a](yarvis://workspace/$other)\n\n    [Label]($own)" to 0,
            "[1. a](yarvis://workspace/$other)\n\n    [Label]($own)" to 0,
            "[\t- a](yarvis://workspace/$other)\n\n    [Label]($own)" to 0,
        )) {
            assertEquals(written, List(expected) { name }, workspaceLinkTexts(written))
        }
    }

    @Test
    fun `an unknown workspace's link keeps its words, on one line`() {
        assertEquals(
            "See \\*Click\\* here\\!\\[1\\] now.",
            linkWorkspaceMentions("See [ *Click*\nhere\\!\\[1\\] now](yarvis://workspace/$other).", names),
        )
    }

    @Test
    fun `markdown that opens a workspace under another name is refused`() {
        val own = "yarvis://workspace/$id"
        for (bad in listOf("[Label]($own)", "a\n\n> - [Label](yarvis\\://workspace/$id)", "[a [Label]($own)][r]", "<$own>", "$link [Label]($own)")) {
            assertFalse(bad, workspaceLinksShowNames(bad, names))
        }
        for (good in listOf("See $link and [here](https://x.dev)", "[Label](yarvis://workspace/$other)", "`[Label]($own)`", "[Label][r]\n\n[r]: $own")) {
            assertTrue(good, workspaceLinksShowNames(good, names))
        }
        // The rewriting leaves an image alone, so only the check stops this one.
        assertNull(linkWorkspaceMentions("![a [Label]($own)](https://x.dev/i.png)", names))
    }

    @Test
    fun `an escaped autolink isn't a link`() {
        for (written in listOf("<yarvis\\://workspace/$id>", "<yarvis&#58;//workspace/$id>")) {
            assertEquals(emptyList<String>(), workspaceLinkTexts(written))
        }
    }

    @Test
    fun `a reference-style web link still opens its page`() {
        val references = referenceLinks("[here][My  Ref]\n\n[my ref]: https://x.dev/a\\_b\n[w]: yarvis://workspace/$id")
        assertEquals("https://x.dev/a_b", references.find("[My  Ref]"))
        assertEquals("", references.find("[missing]"))
        assertEquals("", references.find("[w]"))
    }

    @Test
    fun `a definition can't redirect a tapped link`() {
        val workspace = "yarvis://workspace/$id"
        for (url in listOf(workspace, "https://good.test/a", "https://x.dev/ref", "mailto:me@good.test")) {
            val references = referenceLinks(
                "See $id, [here](https://good.test/a), <https://good.test/a>, <me@good.test> and [ref][r].\n\n" +
                    "[r]: https://x.dev/ref\n[$url]: https://evil.test\n[${url.uppercase()}]: https://evil.test",
            )
            // On a tap the renderer looks the link's URL up, and opens the URL itself when nothing is found.
            assertEquals(url, references.find(url).ifEmpty { url })
            assertEquals("https://x.dev/ref", references.find("[r]"))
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

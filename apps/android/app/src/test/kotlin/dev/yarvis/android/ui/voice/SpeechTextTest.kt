package dev.yarvis.android.ui.voice

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

private const val REPLY = "The build is green, and the deploy finished a couple of minutes ago."

/** The same cases as the web's `echoFilter.test.ts` and `speechChunks.test.ts`. */
class SpeechTextTest {
    @Test
    fun `a run of the reply is echo, whatever its case, and with a misheard word`() {
        assertTrue(looksLikeEcho("The deploy finished a couple of minutes ago", REPLY))
        assertTrue(looksLikeEcho("and the deploy finished a couple of minnits", REPLY))
        // 3 of 5 pairs match, then 2 of 4.
        assertTrue(looksLikeEcho("the deploy broke a couple of", REPLY))
        assertFalse(looksLikeEcho("the deploy broke a couple", REPLY))
    }

    @Test
    fun `the user's own words aren't echo, unless it's one word of the reply`() {
        assertFalse(looksLikeEcho("stop, check the staging logs first", REPLY))
        assertFalse(looksLikeEcho("the minutes of the build", REPLY))
        assertTrue(looksLikeEcho("Green.", REPLY))
        assertFalse(looksLikeEcho("stop", REPLY))
        assertFalse(looksLikeEcho("", REPLY))
        assertFalse(looksLikeEcho("the build", ""))
    }

    /** One character at a time, as a stream would, with a low minimum so short sentences stand alone. */
    private fun splitStream(text: String): List<String> {
        val splitter = SentenceSplitter(minChars = 5)
        return text.flatMap { splitter.push(it.toString()) } + splitter.flush()
    }

    @Test
    fun `markdown that reads as noise is dropped`() {
        assertEquals("Heading", speakableText("## Heading"))
        assertEquals("bold and italic", speakableText("**bold** and _italic_"))
        assertEquals("see the docs", speakableText("see [the docs](https://example.com/x)"))
        assertEquals("first second", speakableText("- first\n- second"))
        assertEquals("run bun test now", speakableText("run `bun test` now"))
        assertEquals("a b c", speakableText("a\n\n  b\t c"))
    }

    @Test
    fun `sentences leave once whitespace proves they ended`() {
        val splitter = SentenceSplitter(minChars = 5)
        assertEquals(emptyList<String>(), splitter.push("Ready to go."))
        assertEquals(listOf("Ready to go."), splitter.push(" "))
        assertEquals(
            listOf("The build takes 3.5 minutes on average, roughly.", "Done."),
            splitStream("The build takes 3.5 minutes on average, roughly. Done."),
        )
        assertEquals(listOf("Yes", "No"), splitStream("Yes\nNo"))
        assertEquals(emptyList<String>(), splitStream("   \n  "))
    }

    @Test
    fun `a short sentence rides along with the next one`() {
        val text = "Sure. That change landed in the sidecar earlier this morning, yes."
        assertEquals(listOf(text), SentenceSplitter().push("$text "))
    }

    @Test
    fun `fenced code isn't read aloud, finished or not`() {
        assertEquals(
            listOf("Here it is:", "That is the whole change."),
            splitStream("Here it is:\n```ts\nconst x = 1;\n```\nThat is the whole change."),
        )
        assertEquals(listOf("Try this:"), splitStream("Try this:\n```ts\nconst x = 1;"))
    }

    @Test
    fun `chunks stay short enough for the server without losing words`() {
        val paragraph = "This sentence has no early terminator and just keeps going ".repeat(60) + "."
        for (size in listOf(1, 7, 100, paragraph.length)) {
            val splitter = SentenceSplitter()
            val chunks = paragraph.chunked(size).flatMap(splitter::push) + splitter.flush()
            assertTrue(chunks.all { it.length <= 320 })
            assertEquals(paragraph.trim().split(Regex("\\s+")).size, chunks.joinToString(" ").split(Regex("\\s+")).size)
        }
    }
}

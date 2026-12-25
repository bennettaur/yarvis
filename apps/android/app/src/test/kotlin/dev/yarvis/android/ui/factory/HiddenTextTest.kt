package dev.yarvis.android.ui.factory

import org.junit.Assert.assertEquals
import org.junit.Test

/** The first cases are the web's (`src/lib/hiddenText.test.ts`). */
class HiddenTextTest {
    @Test
    fun `it finds nothing in ordinary markdown`() {
        val text = "# Refunds\n\nSee [the ticket](https://a.test/1) and [a.test/x](https://a.test/x). Done ✔️"
        assertEquals(emptyList<String>(), hiddenParts(text))
    }

    @Test
    fun `it names comments, collapsed sections and invisible characters`() {
        assertEquals(
            listOf("2 invisible or direction-changing character(s)", "1 HTML comment(s)", "1 collapsed section(s)"),
            hiddenParts("a\u200Bb\u202E <!-- psst --> <details>x</details>"),
        )
    }

    @Test
    fun `it isn't fooled by a login in front of the host`() {
        assertEquals(1, hiddenParts("[bank.test](https://bank.test:x@evil.test/)").size)
        // A browser reads the backslash as a slash, so this opens evil.test.
        assertEquals(1, hiddenParts("[bank.test](https://evil.test\\@bank.test/)").size)
    }

    @Test
    fun `it names a link whose text claims another host`() {
        assertEquals(
            listOf("a link that reads \"https://bank.test/login\" but goes to https://evil.test/login"),
            hiddenParts("[https://bank.test/login](https://evil.test/login)"),
        )
        assertEquals(
            "a link that reads \"bank.test/⟦U+202E⟧a\" but goes to https://evil.test/⟦U+200B⟧",
            hiddenParts("[bank.test/\u202Ea](https://evil.test/\u200B)").last(),
        )
        assertEquals(1, hiddenParts("[\u00A0BANK.test\u3000](\u2003<HTTPS://evil.test>)").size)
        assertEquals(emptyList<String>(), hiddenParts("[Bank.TEST](HTTPS://bank.test)"))
    }

    @Test
    fun `it writes invisible characters out, past the first plane too`() {
        val tag = String(Character.toChars(0xE0041))
        assertEquals("a⟦U+200B⟧b⟦U+E0041⟧", showInvisible("a\u200Bb$tag"))
        assertEquals("⟦U+0007⟧\n\t é 🎉", showInvisible("\u0007\n\t é 🎉"))
        assertEquals(1, hiddenParts(tag).size)
    }
}

package dev.yarvis.android.ui.factory

// What a rendered page would hide in text a session wrote, as the web finds it
// (`src/lib/hiddenText.ts`). JavaScript, Java and Android each give `\s` a
// different meaning, so the web's is spelled out.
private const val SPACE = "\u0009\u000A\u000B\u000C\u000D\u0020\u00A0\u1680\u2000\u2001\u2002\u2003\u2004\u2005\u2006\u2007\u2008\u2009\u200A" +
    "\u2028\u2029\u202F\u205F\u3000\uFEFF"

/** Where a link goes, from just after its `](`. */
private val TARGET = Regex("[$SPACE]*<?([^)$SPACE>]+)")
private val LOGIN = Regex("^([hH][tT][tT][pP][sS]?://)?[^/\\\\?#$SPACE]*@")
private val HOST = Regex("^(?:[hH][tT][tT][pP][sS]?://)?((?:[A-Za-z0-9-]+\\.)+[A-Za-z]{2,})(?:[/:?#]|\\z)")
private val DETAILS = Regex("<details", RegexOption.IGNORE_CASE)

/** Characters that show as nothing, or change the direction text reads in. */
private val INVISIBLE = listOf(
    0x0000..0x0008, 0x000B..0x000C, 0x000E..0x001F, 0x007F..0x009F, 0x00AD..0x00AD, 0x034F..0x034F, 0x061C..0x061C,
    0x115F..0x1160, 0x17B4..0x17B5, 0x180B..0x180F, 0x200B..0x200F, 0x202A..0x202E, 0x2060..0x206F, 0x2800..0x2800,
    0x3164..0x3164, 0xFE00..0xFE0E, 0xFEFF..0xFEFF, 0xFFA0..0xFFA0, 0xFFF9..0xFFFB, 0x1D173..0x1D17A, 0xE0000..0xE0FFF,
)

/** Checks plain ASCII first, since it is most of a long doc. */
private fun isInvisible(codePoint: Int) = codePoint !in 0x20..0x7E && INVISIBLE.any { codePoint in it }

private inline fun eachCodePoint(text: String, visit: (Int) -> Unit) {
    var i = 0
    while (i < text.length) {
        val codePoint = text.codePointAt(i)
        visit(codePoint)
        i += Character.charCount(codePoint)
    }
}

/**
 * Visits each markdown link in [text], as the web's link pattern matches them.
 * One pass rather than one regex, which rescans the line from every `[` and
 * would freeze the page on a long line of them.
 */
private inline fun eachLink(text: String, visit: (label: String, target: String) -> Unit) {
    var open = -1
    var i = 0
    while (i < text.length) {
        when (text[i]) {
            '\n' -> open = -1
            '[' -> if (open < 0) open = i
            ']' -> {
                val target = if (open in 0..<i - 1 && text.startsWith("(", i + 1)) TARGET.matchAt(text, i + 2) else null
                if (target != null) {
                    visit(text.substring(open + 1, i), target.groupValues[1])
                    i = target.range.last
                }
                open = -1
            }
        }
        i++
    }
}

/** The host a link's text or target names. A browser reads `a@b` as host `b`. */
private fun hostOf(text: String): String? {
    val trimmed = text.trim { it in SPACE }
    val url = LOGIN.find(trimmed)?.let { it.groupValues[1] + trimmed.substring(it.range.last + 1) } ?: trimmed
    return HOST.find(url)?.groupValues?.get(1)?.lowercase()
}

/** [text] with each invisible character written out, such as `⟦U+200B⟧`. */
fun showInvisible(text: String): String = buildString(text.length) {
    eachCodePoint(text) { c ->
        if (isInvisible(c)) append("⟦U+").append(c.toString(16).uppercase().padStart(4, '0')).append('⟧') else appendCodePoint(c)
    }
}

/** What a rendered page would hide in [text], one line each. */
fun hiddenParts(text: String): List<String> = buildList {
    var invisible = 0
    eachCodePoint(text) { if (isInvisible(it)) invisible++ }
    if (invisible > 0) add("$invisible invisible or direction-changing character(s)")
    val comments = text.split("<!--").size - 1
    if (comments > 0) add("$comments HTML comment(s)")
    val collapsed = DETAILS.findAll(text).count()
    if (collapsed > 0) add("$collapsed collapsed section(s)")
    eachLink(text) { label, target ->
        val shown = hostOf(label)
        if (shown != null && shown != hostOf(target)) {
            add("a link that reads \"${showInvisible(label)}\" but goes to ${showInvisible(target)}")
        }
    }
}

/** The sentence warning about what [text] hides, or null when it hides nothing. */
fun hiddenWarning(text: String, subject: String): String? =
    hiddenParts(text).takeIf { it.isNotEmpty() }?.let { "$subject has ${it.joinToString(", ")}." }

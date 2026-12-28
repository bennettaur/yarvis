package dev.yarvis.android.ui.voice

/** Below this a sentence end is ignored, so "Hi." doesn't become its own call. */
private const val DEFAULT_MIN_CHARS = 60

/** Above this a chunk is cut at a word break. Must stay within the server's `MAX_SPEECH_CHARS`. */
private const val DEFAULT_MAX_CHARS = 320

private const val FENCE = "```"

private val MARKDOWN_NOISE = listOf(
    Regex("""!\[([^\]]*)\]\([^)]*\)""") to "$1",
    Regex("""\[([^\]]*)\]\([^)]*\)""") to "$1",
    Regex("""`([^`]*)`""") to "$1",
    Regex("""^\s{0,3}#{1,6}\s+""", RegexOption.MULTILINE) to "",
    Regex("""^\s{0,3}>\s?""", RegexOption.MULTILINE) to "",
    Regex("""^\s*[-*+]\s+""", RegexOption.MULTILINE) to "",
    Regex("""^\s*\d+[.)]\s+""", RegexOption.MULTILINE) to "",
    Regex("""[*_~]{1,3}""") to "",
    Regex("""\s+""") to " ",
)

/** Strips markdown that reads as noise aloud and collapses the whitespace. */
fun speakableText(markdown: String): String =
    MARKDOWN_NOISE.fold(markdown) { text, (pattern, replacement) -> text.replace(pattern, replacement) }.trim()

/**
 * Splits a streaming reply into speakable chunks, as `src/lib/speechChunks.ts`
 * does, so speech starts about a sentence behind the model. Fenced code is
 * dropped rather than spelled out.
 */
class SentenceSplitter(private val minChars: Int = DEFAULT_MIN_CHARS, private val maxChars: Int = DEFAULT_MAX_CHARS) {
    private var buffer = ""
    private var inFence = false

    /** Feeds what arrived, returning whatever chunks it completed. */
    fun push(delta: String): List<String> {
        buffer += delta
        return drain(final = false)
    }

    /** Ends the reply, returning the trailing partial sentence as a last chunk. */
    fun flush(): List<String> = drain(final = true)

    private fun drain(final: Boolean): List<String> {
        val chunks = mutableListOf<String>()
        fun emit(raw: String) {
            speakableText(raw).takeIf { it.isNotEmpty() }?.let(chunks::add)
        }
        while (true) {
            val fence = buffer.indexOf(FENCE)
            if (inFence) {
                if (fence == -1) {
                    if (final) buffer = ""
                    return chunks
                }
                buffer = buffer.substring(fence + FENCE.length)
                inFence = false
                continue
            }
            val speakable = if (fence == -1) buffer else buffer.substring(0, fence)
            val boundary = findBoundary(speakable)
            if (boundary != null) {
                emit(buffer.substring(0, boundary))
                buffer = buffer.substring(boundary)
                continue
            }
            if (fence != -1) {
                emit(speakable)
                buffer = buffer.substring(fence + FENCE.length)
                inFence = true
                continue
            }
            if (final) {
                emit(buffer)
                buffer = ""
            }
            return chunks
        }
    }

    /**
     * Index just past the first sentence end in [text], or null when none is far
     * enough in yet. An end counts only once whitespace follows it, or "3.5"
     * would split. The search stops at [maxChars], so one large delta can't make
     * a chunk the server refuses.
     */
    private fun findBoundary(text: String): Int? {
        for (i in 0 until minOf(text.length, maxChars)) {
            val ch = text[i]
            if (ch == '\n') return i + 1
            if (ch !in ".!?…") continue
            // Closing quotes and brackets belong to the sentence that ends before them.
            var end = i + 1
            while (end < text.length && text[end] in "\"')]") end++
            if (end < text.length && text[end].isWhitespace() && end >= minChars) return end
        }
        if (text.length < maxChars) return null
        val wordBreak = text.lastIndexOf(' ', maxChars)
        return if (wordBreak > minChars) wordBreak else maxChars
    }
}

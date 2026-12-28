package dev.yarvis.android.ui.voice

// Spots a continuous-mode turn that is the assistant's own spoken reply coming
// back through the microphone, as `src/lib/echoFilter.ts` does.

/**
 * Share of a transcript's word pairs that must also be word pairs of the reply.
 * Below 1 because speech-to-text mishears a word now and then, and each
 * misheard word breaks the two pairs around it.
 */
private const val ECHO_PAIR_SHARE = 0.6

private val NOT_A_WORD = Regex("""[^\p{L}\p{N}']+""")

private fun words(text: String): List<String> = text.lowercase().split(NOT_A_WORD).filter { it.isNotEmpty() }

/** Words in [text], counted the way the echo check counts them. */
fun wordCount(text: String): Int = words(text).size

/**
 * True when most of [transcript]'s adjacent word pairs also appear somewhere in
 * [spokenReply]. Pairs rather than single words, so the user's own words said
 * over a long reply aren't dropped just because each one appears in it. A
 * one-word turn that is also a word of the reply is still dropped.
 */
fun looksLikeEcho(transcript: String, spokenReply: String): Boolean {
    val heard = words(transcript)
    if (heard.isEmpty()) return false
    val reply = words(spokenReply)
    if (heard.size == 1) return heard.single() in reply
    val replyPairs = reply.zipWithNext().toSet()
    val pairs = heard.zipWithNext()
    return pairs.count { it in replyPairs }.toDouble() / pairs.size >= ECHO_PAIR_SHARE
}

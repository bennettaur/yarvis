package dev.yarvis.android.ui.headsdown

// Heads-down mode refers to workspaces by their id, a UUID. These turn an id
// the user has a workspace for into a link named after the workspace. An id
// that matches no workspace is left as written.

private const val UUID_PATTERN = "[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}"

// A standalone id only: one inside a path or URL is part of that, not a mention.
private val MENTION = Regex("(?<![\\w/-])$UUID_PATTERN(?![\\w/-])", RegexOption.IGNORE_CASE)
private val EXACT_ID = Regex(UUID_PATTERN, RegexOption.IGNORE_CASE)
private const val WORKSPACE_SCHEME = "yarvis://workspace/"

data class MentionSegment(val text: String, val workspaceId: String? = null)

/** Splits [text] around the ids of known workspaces. [names] is keyed by lowercase id. */
fun splitWorkspaceMentions(text: String, names: Map<String, String>): List<MentionSegment> {
    val segments = mutableListOf<MentionSegment>()
    var last = 0
    for (match in MENTION.findAll(text)) {
        val id = match.value.lowercase()
        val name = names[id] ?: continue
        if (match.range.first > last) segments += MentionSegment(text.substring(last, match.range.first))
        segments += MentionSegment(name, id)
        last = match.range.last + 1
    }
    if (last < text.length) segments += MentionSegment(text.substring(last))
    return segments
}

/** The workspace a `yarvis://workspace/<id>` link names, if the user has it. */
fun linkedWorkspace(url: String, names: Map<String, String>): String? {
    if (!url.startsWith(WORKSPACE_SCHEME)) return null
    val id = url.removePrefix(WORKSPACE_SCHEME).lowercase()
    return id.takeIf { EXACT_ID.matches(it) && it in names }
}

private val FENCE = Regex("^\\s*(`{3,}|~{3,})")

// A code span, or a whole [label](target) link, both of which hold ids that aren't plain mentions.
private val SPAN = Regex("(`+)(.+?)\\1|\\[[^\\]]*]\\([^)]*\\)")

/**
 * [markdown] with the ids of known workspaces turned into links. Fenced code
 * and existing links stay as they are, as does inline code with more in it
 * than one id.
 */
fun linkWorkspaceMentions(markdown: String, names: Map<String, String>): String {
    if (names.isEmpty() || !EXACT_ID.containsMatchIn(markdown)) return markdown
    var fence: String? = null
    return markdown.split('\n').joinToString("\n") { line ->
        val marker = FENCE.find(line)?.groupValues?.get(1)
        val open = fence
        when {
            open == null && marker != null -> line.also { fence = marker }
            open == null -> linkLine(line, names)
            else -> line.also { if (marker != null && marker.startsWith(open)) fence = null }
        }
    }
}

private fun linkLine(line: String, names: Map<String, String>): String = buildString {
    var last = 0
    for (span in SPAN.findAll(line)) {
        append(linkText(line.substring(last, span.range.first), names))
        val code = span.groups[2]?.value?.trim()?.lowercase()
        val name = names[code]
        append(if (code != null && name != null) workspaceLink(code, name) else span.value)
        last = span.range.last + 1
    }
    append(linkText(line.substring(last), names))
}

private fun linkText(text: String, names: Map<String, String>): String =
    splitWorkspaceMentions(text, names).joinToString("") { if (it.workspaceId != null) workspaceLink(it.workspaceId, it.text) else it.text }

private fun workspaceLink(id: String, name: String): String =
    "[${name.replace(MARKDOWN_SPECIALS) { "\\" + it.value }}]($WORKSPACE_SCHEME$id)"

private val MARKDOWN_SPECIALS = Regex("[\\\\`*_\\[\\]<>]")

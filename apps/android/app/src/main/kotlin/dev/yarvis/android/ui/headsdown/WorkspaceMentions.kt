package dev.yarvis.android.ui.headsdown

import org.intellij.markdown.IElementType
import org.intellij.markdown.MarkdownElementTypes
import org.intellij.markdown.MarkdownTokenTypes
import org.intellij.markdown.ast.ASTNode
import org.intellij.markdown.flavours.gfm.GFMFlavourDescriptor
import org.intellij.markdown.flavours.gfm.GFMTokenTypes
import org.intellij.markdown.parser.CancellationToken
import org.intellij.markdown.parser.MarkdownParser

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

/** The id a `yarvis://workspace/<id>` link names, or null for any other link. */
private fun workspaceIdOf(url: String): String? {
    if (!url.startsWith(WORKSPACE_SCHEME)) return null
    return url.removePrefix(WORKSPACE_SCHEME).lowercase().takeIf(EXACT_ID::matches)
}

/** The workspace a `yarvis://workspace/<id>` link names, if the user has it. */
fun linkedWorkspace(url: String, names: Map<String, String>): String? = workspaceIdOf(url)?.takeIf { it in names }

private val PARSER = MarkdownParser(GFMFlavourDescriptor(), true, CancellationToken.NonCancellable)

// Where an id is never a mention: code, HTML, and links that go somewhere else.
private val LEFT_ALONE = setOf(
    MarkdownElementTypes.CODE_FENCE, MarkdownElementTypes.CODE_BLOCK, MarkdownElementTypes.HTML_BLOCK,
    MarkdownElementTypes.IMAGE, MarkdownElementTypes.LINK_DEFINITION, MarkdownTokenTypes.HTML_TAG, GFMTokenTypes.GFM_AUTOLINK,
)

/** A stretch of the markdown to replace, or with a null [text] to leave alone. */
private class Span(val range: IntRange, val text: String?)

/**
 * [markdown] with the ids of known workspaces turned into links. A workspace
 * link the text wrote itself shows the workspace's real name, whatever label it
 * chose, and becomes plain text when the user has no such workspace. Code
 * blocks, bare URLs and other links stay as they are, as does inline code with
 * more in it than one id.
 */
fun linkWorkspaceMentions(markdown: String, names: Map<String, String>): String {
    if (!EXACT_ID.containsMatchIn(markdown)) return markdown
    val spans = mutableListOf<Span>()
    val tree = PARSER.buildMarkdownTreeFromString(markdown as CharSequence)
    val definitions = mutableMapOf<String, String>()
    collectDefinitions(tree, markdown, definitions)
    collectSpans(tree, markdown, names, definitions, spans)
    val mentions = MENTION.findAll(markdown).mapNotNull { match ->
        val id = match.value.lowercase()
        val name = names[id]
        if (name == null || spans.any { it.range.first <= match.range.last && match.range.first <= it.range.last }) return@mapNotNull null
        Span(match.range, workspaceLink(id, name))
    }
    return buildString {
        var last = 0
        for (span in (spans + mentions).filter { it.text != null }.sortedBy { it.range.first }) {
            append(markdown, last, span.range.first)
            append(span.text)
            last = span.range.last + 1
        }
        append(markdown, last, markdown.length)
    }
}

/** Fills [definitions] with the target of each `[ref]: target` line, by its [referenceKey]. */
private fun collectDefinitions(node: ASTNode, markdown: String, definitions: MutableMap<String, String>) {
    if (node.type != MarkdownElementTypes.LINK_DEFINITION) {
        node.children.forEach { collectDefinitions(it, markdown, definitions) }
        return
    }
    val ref = node.child(MarkdownElementTypes.LINK_LABEL)?.source(markdown) ?: return
    val url = node.child(MarkdownElementTypes.LINK_DESTINATION)?.source(markdown) ?: return
    // Markdown goes by the first definition when a reference has several.
    definitions.getOrPut(referenceKey(ref)) { url.removeSurrounding("<", ">") }
}

/** Markdown matches references whatever their case and spacing. */
private fun referenceKey(ref: String): String =
    ref.removeSurrounding("[", "]").trim().replace(WHITESPACE, " ").lowercase()

private val WHITESPACE = Regex("\\s+")

private fun collectSpans(
    node: ASTNode,
    markdown: String,
    names: Map<String, String>,
    definitions: Map<String, String>,
    spans: MutableList<Span>,
) {
    val range = node.startOffset until node.endOffset
    val source = node.source(markdown)
    when (node.type) {
        in LEFT_ALONE -> spans += Span(range, null)
        MarkdownElementTypes.CODE_SPAN -> {
            val id = source.trim('`').trim().lowercase()
            spans += Span(range, names[id]?.let { workspaceLink(id, it) })
        }
        MarkdownElementTypes.INLINE_LINK -> {
            // A target written as <url> parses as an autolink, not a destination.
            val url = node.child(MarkdownElementTypes.LINK_DESTINATION, MarkdownElementTypes.AUTOLINK)?.source(markdown).orEmpty()
            val label = node.child(MarkdownElementTypes.LINK_TEXT)?.source(markdown).orEmpty().removeSurrounding("[", "]")
            spans += Span(range, ownWorkspaceLink(url.removeSurrounding("<", ">"), label, names))
        }
        MarkdownElementTypes.FULL_REFERENCE_LINK, MarkdownElementTypes.SHORT_REFERENCE_LINK -> {
            val ref = node.child(MarkdownElementTypes.LINK_LABEL)?.source(markdown).orEmpty()
            // `[ref]` and `[ref][]` have no text of their own, so they show the reference.
            val label = (node.child(MarkdownElementTypes.LINK_TEXT)?.source(markdown) ?: ref).removeSurrounding("[", "]")
            spans += Span(range, definitions[referenceKey(ref)]?.let { ownWorkspaceLink(it, label, names) })
        }
        MarkdownElementTypes.AUTOLINK -> {
            val url = source.removeSurrounding("<", ">")
            spans += Span(range, ownWorkspaceLink(url, url, names))
        }
        else -> node.children.forEach { collectSpans(it, markdown, names, definitions, spans) }
    }
}

private fun ASTNode.source(markdown: String): String = markdown.substring(startOffset, endOffset)

private fun ASTNode.child(vararg types: IElementType): ASTNode? = children.firstOrNull { it.type in types }

/** What replaces a workspace link the text wrote, or null for a link to anywhere else. */
private fun ownWorkspaceLink(url: String, label: String, names: Map<String, String>): String? {
    val id = workspaceIdOf(url) ?: return null
    return names[id]?.let { workspaceLink(id, it) } ?: label
}

private fun workspaceLink(id: String, name: String): String =
    "[${name.replace(MARKDOWN_SPECIALS) { "\\" + it.value }}]($WORKSPACE_SCHEME$id)"

private val MARKDOWN_SPECIALS = Regex("[\\\\`*_\\[\\]<>|~]")

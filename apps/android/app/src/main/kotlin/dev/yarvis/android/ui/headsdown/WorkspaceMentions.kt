package dev.yarvis.android.ui.headsdown

import com.mikepenz.markdown.model.ReferenceLinkHandler
import com.mikepenz.markdown.utils.EntityConverter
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

private val LINKS = setOf(
    MarkdownElementTypes.INLINE_LINK, MarkdownElementTypes.FULL_REFERENCE_LINK, MarkdownElementTypes.SHORT_REFERENCE_LINK,
    MarkdownElementTypes.AUTOLINK,
)

/** A stretch of the markdown to replace, or with a null [text] to leave alone. */
private class Span(val range: IntRange, val text: String?)

/**
 * [markdown] with the ids of known workspaces turned into links. A workspace
 * link the text wrote itself shows the workspace's real name, whatever label it
 * chose, and becomes plain text when the user has no such workspace. Code
 * blocks, bare URLs and other links stay as they are, as does inline code with
 * more in it than one id.
 *
 * Null when the result would still open a workspace under another name. The
 * text must then be shown without markdown.
 */
fun linkWorkspaceMentions(markdown: String, names: Map<String, String>): String? =
    rewriteMentions(markdown, names).takeIf { workspaceLinksShowNames(it, names) }

/**
 * Whether every link in [markdown] that opens a workspace shows its name. The
 * rewritten text is parsed again to be shown, and an edit can change what the
 * text around it means.
 */
internal fun workspaceLinksShowNames(markdown: String, names: Map<String, String>): Boolean {
    fun check(node: ASTNode): Boolean {
        val source = node.source(markdown)
        val target = when (node.type) {
            MarkdownElementTypes.INLINE_LINK -> node.child(MarkdownElementTypes.LINK_DESTINATION)?.source(markdown)
            MarkdownElementTypes.AUTOLINK -> source
            // [referenceLinks] never opens a workspace.
            else -> null
        }
        val id = target?.let { linkedWorkspace(linkTarget(it), names) }
        return (id == null || source == workspaceLink(id, names.getValue(id))) && node.children.all(::check)
    }
    return check(PARSER.buildMarkdownTreeFromString(markdown as CharSequence))
}

private fun rewriteMentions(markdown: String, names: Map<String, String>): String {
    val spans = mutableListOf<Span>()
    val tree = PARSER.buildMarkdownTreeFromString(markdown as CharSequence)
    collectSpans(tree, markdown, names, definitionsIn(tree, markdown), spans)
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

/**
 * Resolves the reference-style links [linkWorkspaceMentions] left in
 * [markdown]. The renderer's own handler also takes every inline link as a
 * definition, so `[Label][api]` could open whatever a link reading "api" does.
 */
fun referenceLinks(markdown: String): ReferenceLinkHandler {
    val definitions = definitionsIn(PARSER.buildMarkdownTreeFromString(markdown as CharSequence), markdown)
    return object : ReferenceLinkHandler {
        override fun store(label: String, destination: String?) = Unit

        // The renderer asks for a reference as `[ref]` when it draws one, and for the bare URL of any
        // link the user taps. A URL has no definition, or `[https://a.test]: https://b.test` would
        // redirect it. A workspace opens only from a link that shows its name. Empty means no target.
        override fun find(label: String): String {
            if (!label.startsWith("[") || !label.endsWith("]")) return ""
            return definitions[referenceKey(label)]?.takeIf { workspaceIdOf(it) == null }.orEmpty()
        }
    }
}

private fun definitionsIn(tree: ASTNode, markdown: String): Map<String, String> =
    mutableMapOf<String, String>().also { collectDefinitions(tree, markdown, it) }

/** Fills [definitions] with the target of each `[ref]: target` line, by its [referenceKey]. */
private fun collectDefinitions(node: ASTNode, markdown: String, definitions: MutableMap<String, String>) {
    if (node.type != MarkdownElementTypes.LINK_DEFINITION) {
        node.children.forEach { collectDefinitions(it, markdown, definitions) }
        return
    }
    val ref = node.child(MarkdownElementTypes.LINK_LABEL)?.source(markdown) ?: return
    val url = node.child(MarkdownElementTypes.LINK_DESTINATION)?.source(markdown) ?: return
    // Markdown goes by the first definition when a reference has several.
    definitions.getOrPut(referenceKey(unescape(ref))) { linkTarget(url) }
}

/** [text] as the renderer reads it, with backslash escapes and entities such as `&#58;` resolved. */
private fun unescape(text: String): String = EntityConverter.replaceEntities(text, true, true)

private fun linkTarget(source: String): String = unescape(source.removeSurrounding("<", ">"))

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
            spans += Span(range, ownWorkspaceLink(linkTarget(url), label, names))
        }
        MarkdownElementTypes.FULL_REFERENCE_LINK, MarkdownElementTypes.SHORT_REFERENCE_LINK -> {
            val ref = node.child(MarkdownElementTypes.LINK_LABEL)?.source(markdown).orEmpty()
            // `[ref]` and `[ref][]` have no text of their own, so they show the reference.
            val label = (node.child(MarkdownElementTypes.LINK_TEXT)?.source(markdown) ?: ref).removeSurrounding("[", "]")
            val replacement = definitions[referenceKey(unescape(ref))]?.let { ownWorkspaceLink(it, label, names) }
            spans += Span(range, replacement)
            if (replacement == null) collectNestedLinks(node, markdown, names, definitions, spans)
        }
        MarkdownElementTypes.AUTOLINK -> {
            val url = source.removeSurrounding("<", ">")
            spans += Span(range, ownWorkspaceLink(unescape(url), url, names))
        }
        else -> node.children.forEach { collectSpans(it, markdown, names, definitions, spans) }
    }
}

/**
 * The renderer opens a link inside a reference-style link's text, so those are
 * named too. An inline link's text can't hold another inline link.
 */
private fun collectNestedLinks(
    node: ASTNode,
    markdown: String,
    names: Map<String, String>,
    definitions: Map<String, String>,
    spans: MutableList<Span>,
) {
    for (child in node.children) {
        if (child.type in LINKS) collectSpans(child, markdown, names, definitions, spans) else collectNestedLinks(child, markdown, names, definitions, spans)
    }
}

private fun ASTNode.source(markdown: String): String = markdown.substring(startOffset, endOffset)

private fun ASTNode.child(vararg types: IElementType): ASTNode? = children.firstOrNull { it.type in types }

/** What replaces a workspace link the text wrote, or null for a link to anywhere else. */
private fun ownWorkspaceLink(url: String, label: String, names: Map<String, String>): String? {
    val id = workspaceIdOf(url) ?: return null
    return names[id]?.let { workspaceLink(id, it) } ?: plainText(label)
}

/** [label] on one line, with its punctuation escaped so none of it reads as markdown. */
private fun plainText(label: String): String =
    label.trim().replace(LINE_BREAK, " ").replace(PUNCTUATION) { if (it.value.length > 1) it.value else "\\" + it.value }

private fun workspaceLink(id: String, name: String): String =
    "[${name.replace(MARKDOWN_SPECIALS) { "\\" + it.value }}]($WORKSPACE_SCHEME$id)"

private val LINE_BREAK = Regex("\\s*[\\r\\n]\\s*")

/** ASCII punctuation. A character that is already escaped matches with its backslash, and stays as it is. */
private val PUNCTUATION = Regex("\\\\?[!-/:-@\\[-`{-~]")

private val MARKDOWN_SPECIALS = Regex("[\\\\`*_\\[\\]<>|~]")

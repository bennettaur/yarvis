package dev.yarvis.android.ui.artifacts

import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.ui.platform.LocalUriHandler
import androidx.compose.ui.platform.UriHandler
import dev.yarvis.android.api.Artifact
import dev.yarvis.android.api.ToolActivity
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.contentOrNull

private const val PREFIX = "yarvis://artifact/"
private const val UUID_PATTERN = "[0-9a-fA-F]{8}(?:-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12}"
private val ARTIFACT_ID = Regex(UUID_PATTERN)

/** The id in a `yarvis://artifact/<id>` link. Anything not exactly that shape is null, so a mangled link stays inert. */
fun parseArtifactLink(href: String): String? {
    if (!href.startsWith(PREFIX)) return null
    val id = href.removePrefix(PREFIX).removeSuffix("/")
    return if (ARTIFACT_ID.matches(id)) id.lowercase() else null
}

sealed interface LinkAction {
    data class Browse(val url: String) : LinkAction
    data class OpenArtifact(val id: String) : LinkAction
    data object Ignore : LinkAction
}

/**
 * What tapping a link in model-written text does. Only web pages leave the
 * app, never another app's deep link or an `intent:` URI. [appLinks] is false
 * for an untrusted artifact, whose text doesn't get to move the app around.
 */
fun linkAction(href: String, appLinks: Boolean): LinkAction {
    val scheme = href.substringBefore(':', "").lowercase()
    if (scheme == "https" || scheme == "http") return LinkAction.Browse(href)
    val artifact = if (appLinks) parseArtifactLink(href) else null
    return artifact?.let(LinkAction::OpenArtifact) ?: LinkAction.Ignore
}

/** What opens the artifact links in [artifact]'s text: [open], or nothing when it's untrusted. */
fun linkOpenerFor(artifact: Artifact, open: (String) -> Unit): ((String) -> Unit)? = open.takeUnless { artifact.untrusted }

private val LINKING_TOOLS = setOf("create_artifact", "update_artifact", "create_diagram", "update_diagram")
private val TOOLS_WITH_ID = setOf("get_artifact", "update_artifact", "update_diagram")

// A quote inside a JSON string is escaped, so a title or an element's text can't pose as this key.
private val RESULT_LINK = Regex("\"link\"\\s*:\\s*\"$PREFIX($UUID_PATTERN)\"")

/** The artifact a finished tool call read or wrote. An MCP server's tool may share a name, so only built-in ones count. */
fun artifactOf(call: ToolActivity): String? {
    if (call.server != null || call.status != "ok") return null
    val result = call.result ?: return null
    if (result.startsWith("{\"error\"")) return null
    if (call.name in LINKING_TOOLS) RESULT_LINK.find(result)?.let { return it.groupValues[1].lowercase() }
    if (call.name !in TOOLS_WITH_ID) return null
    // `get_artifact`'s result has no link, and a stored result is cut at a length limit, which can lose one.
    val id = ((call.args as? JsonObject)?.get("id") as? JsonPrimitive)?.contentOrNull ?: return null
    return if (ARTIFACT_ID.matches(id)) id.lowercase() else null
}

/**
 * Follows links in [content] by [linkAction]. Without [onOpenArtifact], artifact
 * links do nothing. [openInApp] may take a link first, returning true when it did.
 */
@Composable
fun ModelLinks(onOpenArtifact: ((String) -> Unit)?, openInApp: (String) -> Boolean = { false }, content: @Composable () -> Unit) {
    val system = LocalUriHandler.current
    val open by rememberUpdatedState(onOpenArtifact)
    val takeLink by rememberUpdatedState(openInApp)
    val handler = remember(system) {
        object : UriHandler {
            override fun openUri(uri: String) {
                if (takeLink(uri)) return
                when (val action = linkAction(uri, appLinks = open != null)) {
                    is LinkAction.Browse -> system.openUri(action.url)
                    is LinkAction.OpenArtifact -> open?.invoke(action.id)
                    LinkAction.Ignore -> {}
                }
            }
        }
    }
    CompositionLocalProvider(LocalUriHandler provides handler, content = content)
}

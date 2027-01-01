package dev.yarvis.android.ui.artifacts

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalUriHandler
import androidx.compose.ui.platform.UriHandler
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.unit.dp
import dev.yarvis.android.api.ToolActivity
import dev.yarvis.android.ui.factory.showInvisible
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.contentOrNull
import okhttp3.HttpUrl.Companion.toHttpUrlOrNull

private const val PREFIX = "yarvis://artifact/"
private const val TAB_PREFIX = "yarvis://tab/"
private const val UUID_PATTERN = "[0-9a-fA-F]{8}(?:-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12}"
private val ARTIFACT_ID = Regex(UUID_PATTERN)

/** The id in a `yarvis://artifact/<id>` link. Anything not exactly that shape is null, so a mangled link stays inert. */
fun parseArtifactLink(href: String): String? {
    if (!href.startsWith(PREFIX)) return null
    val id = href.removePrefix(PREFIX).removeSuffix("/")
    return if (ARTIFACT_ID.matches(id)) id.lowercase() else null
}

/** A page of this app that a `yarvis://tab/<id>` link names, by the web's nav id. */
enum class AppPlace(val id: String) {
    Chat("chat"),
    Workspaces("workspaces"),
    HeadsDown("heads-down"),
    Terminal("terminal"),
    Tasks("tasks"),
    Automations("jobs"),
    Factory("factory"),
}

/** The page a `yarvis://tab/<id>` link opens, or null for one this app doesn't have, so the link stays inert. */
fun parseAppPlace(href: String): AppPlace? {
    if (!href.startsWith(TAB_PREFIX)) return null
    val id = href.removePrefix(TAB_PREFIX).removeSuffix("/")
    return AppPlace.entries.find { it.id == id }
}

sealed interface LinkAction {
    data class Browse(val url: String) : LinkAction

    /** Show the whole address and ask before opening it. */
    data class AskToBrowse(val url: String) : LinkAction
    data class OpenPlace(val place: AppPlace) : LinkAction
    data class OpenArtifact(val id: String) : LinkAction
    data object Ignore : LinkAction
}

/**
 * What tapping a link in model-written text does. Only web pages leave the
 * app, never another app's deep link or an `intent:` URI. An [untrusted] text
 * doesn't get to move the app around, and its web links ask first, since a
 * phone has no hover to show where a link goes.
 */
fun linkAction(href: String, untrusted: Boolean): LinkAction {
    val scheme = href.substringBefore(':', "").lowercase()
    if (scheme == "https" || scheme == "http") {
        if (!untrusted) return LinkAction.Browse(href)
        // The parsed form is what opens, so the site the dialog names can't differ from the browser's reading.
        return href.toHttpUrlOrNull()?.let { LinkAction.AskToBrowse(it.toString()) } ?: LinkAction.Ignore
    }
    if (untrusted) return LinkAction.Ignore
    return parseArtifactLink(href)?.let(LinkAction::OpenArtifact)
        ?: parseAppPlace(href)?.let(LinkAction::OpenPlace)
        ?: LinkAction.Ignore
}

/**
 * The site a web link really goes to, read as a browser reads it: in
 * `https://google.com@evil.example` that is `evil.example`. Null when it has none.
 */
fun linkHost(url: String): String? = url.toHttpUrlOrNull()?.host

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
 * Follows links in [content] by [linkAction]. Without [onOpenArtifact] or
 * [onOpenPlace], links of that kind do nothing. [openInApp] may take a link
 * first, returning true when it did.
 */
@Composable
fun ModelLinks(
    untrusted: Boolean,
    onOpenArtifact: ((String) -> Unit)?,
    onOpenPlace: ((AppPlace) -> Unit)? = null,
    openInApp: (String) -> Boolean = { false },
    content: @Composable () -> Unit,
) {
    val system = LocalUriHandler.current
    val openArtifact by rememberUpdatedState(onOpenArtifact)
    val openPlace by rememberUpdatedState(onOpenPlace)
    val asksFirst by rememberUpdatedState(untrusted)
    val takeLink by rememberUpdatedState(openInApp)
    var asking by rememberSaveable { mutableStateOf<String?>(null) }
    val handler = remember(system) {
        object : UriHandler {
            override fun openUri(uri: String) {
                if (takeLink(uri)) return
                when (val action = linkAction(uri, asksFirst)) {
                    is LinkAction.Browse -> system.openUri(action.url)
                    is LinkAction.AskToBrowse -> asking = action.url
                    is LinkAction.OpenArtifact -> openArtifact?.invoke(action.id)
                    is LinkAction.OpenPlace -> openPlace?.invoke(action.place)
                    LinkAction.Ignore -> {}
                }
            }
        }
    }
    CompositionLocalProvider(LocalUriHandler provides handler, content = content)
    asking?.let { url ->
        OpenLinkDialog(
            url,
            onOpen = {
                asking = null
                system.openUri(url)
            },
            onDismiss = { asking = null },
        )
    }
}

@Composable
private fun OpenLinkDialog(url: String, onOpen: () -> Unit, onDismiss: () -> Unit) {
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text("Open this link?") },
        text = {
            Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                Text("Someone else may have written it. It goes to ${linkHost(url)}:")
                Text(showInvisible(url), fontFamily = FontFamily.Monospace)
            }
        },
        confirmButton = { TextButton(onClick = onOpen) { Text("Open") } },
        dismissButton = { TextButton(onClick = onDismiss) { Text("Cancel") } },
    )
}

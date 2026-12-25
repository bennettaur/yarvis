package dev.yarvis.android.ui.headsdown

import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TimePicker
import androidx.compose.material3.rememberTimePickerState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.LinkAnnotation
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.TextLinkStyles
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.withLink
import androidx.compose.ui.unit.dp
import com.mikepenz.markdown.m3.Markdown
import dev.yarvis.android.ui.artifacts.ModelLinks
import java.time.LocalTime
import kotlinx.coroutines.delay
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonElement

internal val Amber = Color(0xFFC08A00)
internal val Emerald = Color(0xFF10B981)
internal val Sky = Color(0xFF0EA5E9)
internal val Violet = Color(0xFF8B5CF6)

internal val muted: Color @Composable get() = MaterialTheme.colorScheme.onSurfaceVariant

/** The workspaces text on the page may name by id, and what opening one, or an artifact, does. */
internal class WorkspaceLinks(
    val names: Map<String, String>,
    val openArtifact: (id: String) -> Unit,
    val open: (id: String, name: String) -> Unit,
)

/** Text with the ids of known workspaces shown as links named after them. */
@Composable
internal fun MentionText(
    text: String,
    links: WorkspaceLinks,
    modifier: Modifier = Modifier,
    style: TextStyle = MaterialTheme.typography.bodyMedium,
    color: Color = Color.Unspecified,
) {
    val linkStyle = TextLinkStyles(SpanStyle(color = MaterialTheme.colorScheme.primary))
    val shown = remember(text, links, linkStyle) {
        buildAnnotatedString {
            for (segment in splitWorkspaceMentions(text, links.names)) {
                val id = segment.workspaceId
                if (id == null) {
                    append(segment.text)
                } else {
                    withLink(LinkAnnotation.Clickable(id, linkStyle) { links.open(id, segment.text) }) { append(segment.text) }
                }
            }
        }
    }
    Text(shown, modifier = modifier, style = style, color = color)
}

/**
 * What a pass wrote. It can quote things a pass read, so its links open only a
 * workspace the user has, an artifact, or a web page in the browser. Text whose
 * links can't be trusted to name their workspace shows without markdown.
 */
@Composable
internal fun PassMarkdown(content: String, links: WorkspaceLinks) {
    val linked = remember(content, links) { linkWorkspaceMentions(content, links.names) }
    if (linked == null) {
        MentionText(content, links)
        return
    }
    val references = remember(content) { referenceLinks(content) }
    ModelLinks(
        links.openArtifact,
        openInApp = { url ->
            val id = linkedWorkspace(url, links.names)
            if (id != null) links.open(id, links.names.getValue(id))
            id != null
        },
    ) { Markdown(content = linked, referenceLinkHandler = references) }
}

private val PrettyJson = Json { prettyPrint = true }

/** A tool call's arguments, as indented JSON. */
@Composable
internal fun ArgumentsBlock(args: JsonElement) = CodeBlock(remember(args) { PrettyJson.encodeToString(JsonElement.serializer(), args) })

/** Shows all of [text], wrapped, since the user may be approving it. */
@Composable
internal fun CodeBlock(text: String) {
    Surface(color = MaterialTheme.colorScheme.surfaceVariant, shape = MaterialTheme.shapes.small, modifier = Modifier.fillMaxWidth()) {
        Text(
            text,
            style = MaterialTheme.typography.bodySmall,
            fontFamily = FontFamily.Monospace,
            modifier = Modifier.padding(8.dp),
        )
    }
}

@Composable
internal fun ErrorText(text: String?, modifier: Modifier = Modifier) {
    if (text != null) Text(text, color = MaterialTheme.colorScheme.error, style = MaterialTheme.typography.bodySmall, modifier = modifier)
}

@Composable
internal fun Note(text: String, modifier: Modifier = Modifier, color: Color = muted) {
    Text(text, style = MaterialTheme.typography.bodySmall, color = color, modifier = modifier)
}

/** A line that shows or hides [content] when tapped. */
@Composable
internal fun Foldable(label: String, key: String, onOpen: () -> Unit = {}, content: @Composable () -> Unit) {
    var open by rememberSaveable(key) { mutableStateOf(false) }
    // An effect, so a line restored open after the app was closed loads too.
    LaunchedEffect(open) { if (open) onOpen() }
    Column {
        Note(
            (if (open) "▾ " else "▸ ") + label,
            Modifier.fillMaxWidth().clickable(onClickLabel = if (open) "Hide" else "Show") {
                open = !open
            }.padding(vertical = 6.dp),
        )
        if (open) content()
    }
}

internal class DialogLink(val label: String, val open: () -> Unit)

/** Asks once more before something that can't be undone. The confirm button waits for [armed]. */
@Composable
internal fun ConfirmDialog(
    question: String,
    confirm: String,
    onConfirm: () -> Unit,
    onDismiss: () -> Unit,
    armed: Boolean = true,
    link: DialogLink? = null,
) {
    AlertDialog(
        onDismissRequest = onDismiss,
        text = {
            Column {
                Text(question)
                if (link != null) TextButton(onClick = link.open) { Text(link.label) }
            }
        },
        confirmButton = {
            TextButton(enabled = armed, onClick = {
                onDismiss()
                onConfirm()
            }) { Text(confirm, color = if (armed) MaterialTheme.colorScheme.error else Color.Unspecified) }
        },
        dismissButton = { TextButton(onClick = onDismiss) { Text("Cancel") } },
    )
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun TimeDialog(title: String, initial: LocalTime, onPick: (LocalTime) -> Unit, onDismiss: () -> Unit) {
    val picker = rememberTimePickerState(initial.hour, initial.minute)
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text(title) },
        text = { TimePicker(picker, modifier = Modifier.verticalScroll(rememberScrollState())) },
        confirmButton = {
            TextButton(onClick = {
                onDismiss()
                onPick(LocalTime.of(picker.hour, picker.minute))
            }) { Text("OK") }
        },
        dismissButton = { TextButton(onClick = onDismiss) { Text("Cancel") } },
    )
}

/** How long the cards and work streams ignore taps after they change. The web's delays. */
internal const val QUESTION_ARMING_MS = 400L
internal const val MERGE_ARMING_MS = 1_200L

/**
 * Whether [shown] has been on screen long enough to tap. It is false from the
 * first frame of every change, so a tap aimed at one card can't answer another
 * that moved under the finger.
 */
@Composable
internal fun rememberArmed(shown: Any, delayMs: Long): Boolean {
    // Kept per change, so going back to what was shown before waits again.
    val armed = remember(shown) { mutableStateOf(false) }
    LaunchedEffect(armed) {
        delay(delayMs)
        armed.value = true
    }
    return armed.value
}

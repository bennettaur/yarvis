package dev.yarvis.android.ui.artifacts

import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Close
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.LifecycleStartEffect
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.viewmodel.compose.viewModel
import com.mikepenz.markdown.m3.Markdown
import com.mikepenz.markdown.model.State
import com.mikepenz.markdown.model.rememberMarkdownState
import dev.yarvis.android.api.Artifact
import dev.yarvis.android.api.ArtifactsApi
import dev.yarvis.android.ui.Amber

/**
 * One artifact, followed while it's on screen so the user can watch the
 * assistant write it. [onClose] adds a close button, for a pane over a chat.
 * [onOpenBesideChat] adds a button that shows it with the chat instead.
 */
@Composable
fun ArtifactPane(
    api: ArtifactsApi,
    id: String,
    onOpenArtifact: (String) -> Unit,
    onOpenPlace: (AppPlace) -> Unit,
    modifier: Modifier = Modifier,
    onClose: (() -> Unit)? = null,
    onOpenBesideChat: (() -> Unit)? = null,
) {
    // A link can swap the artifact in place, which must not inherit the last one's scroll or text.
    key(id) { FollowedArtifact(api, id, onOpenArtifact, onOpenPlace, modifier, onClose, onOpenBesideChat) }
}

@Composable
private fun FollowedArtifact(
    api: ArtifactsApi,
    id: String,
    onOpenArtifact: (String) -> Unit,
    onOpenPlace: (AppPlace) -> Unit,
    modifier: Modifier,
    onClose: (() -> Unit)?,
    onOpenBesideChat: (() -> Unit)?,
) {
    val viewModel = viewModel(key = "artifact:$id") { ArtifactViewModel(api, id) }
    val state by viewModel.state.collectAsStateWithLifecycle()
    LifecycleStartEffect(viewModel) {
        viewModel.follow()
        onStopOrDispose { viewModel.unfollow() }
    }
    val artifact = state.artifact
    Column(modifier.fillMaxSize()) {
        Header(artifact, onClose, onOpenBesideChat.takeUnless { state.deleted })
        HorizontalDivider()
        state.error?.let { Text(it, color = MaterialTheme.colorScheme.error, modifier = Modifier.padding(16.dp)) }
        Box(Modifier.weight(1f).fillMaxWidth()) {
            when {
                state.deleted -> Note("This artifact was deleted.")
                artifact != null -> Content(artifact, onOpenArtifact, onOpenPlace)
                state.error == null -> Column {
                    LinearProgressIndicator(Modifier.fillMaxWidth())
                    Note("Loading the artifact…")
                }
            }
        }
    }
}

@Composable
private fun Header(artifact: Artifact?, onClose: (() -> Unit)?, onOpenBesideChat: (() -> Unit)?) {
    var explain by rememberSaveable { mutableStateOf(false) }
    Column(Modifier.padding(start = 16.dp, end = 4.dp)) {
        Row(Modifier.heightIn(min = 48.dp), verticalAlignment = Alignment.CenterVertically) {
            Text(
                artifact?.title ?: "Artifact",
                style = MaterialTheme.typography.titleMedium,
                maxLines = 2,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.weight(1f),
            )
            if (artifact?.untrusted == true) {
                Text(
                    "untrusted",
                    style = MaterialTheme.typography.labelMedium,
                    color = Amber,
                    modifier = Modifier
                        .clickable(onClickLabel = "Say what untrusted means") { explain = !explain }
                        .padding(12.dp),
                )
            }
            if (onClose != null) {
                IconButton(onClick = onClose) { Icon(Icons.Filled.Close, contentDescription = "Close artifact") }
            }
        }
        if (artifact != null) {
            Row(Modifier.padding(bottom = 8.dp), verticalAlignment = Alignment.CenterVertically) {
                Text(
                    "Source: ${writerLabel(artifact.createdBy)}",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    modifier = Modifier.weight(1f),
                )
                if (onOpenBesideChat != null) TextButton(onClick = onOpenBesideChat) { Text("Open beside chat") }
            }
        }
        if (explain && artifact?.untrusted == true) {
            Text(
                "Something other than you may have shaped this text, such as a web page or a heads-down pass.",
                style = MaterialTheme.typography.bodySmall,
                modifier = Modifier.padding(end = 12.dp, bottom = 8.dp),
            )
        }
    }
}

@Composable
private fun Content(artifact: Artifact, onOpenArtifact: (String) -> Unit, onOpenPlace: (AppPlace) -> Unit) {
    when {
        artifact.isDiagram -> DiagramView(artifact.content)
        artifact.content.isBlank() -> Note("Nothing written yet.")
        else -> ModelLinks(onOpenArtifact, onOpenPlace, untrusted = artifact.untrusted) {
            // The old text stays up while a change is parsed, so the reader keeps their place.
            val markdown = rememberMarkdownState(artifact.content, retainState = true)
            val parsed by markdown.state.collectAsStateWithLifecycle()
            if (parsed is State.Loading) {
                Note("Loading the artifact…")
            } else {
                // Only once there is text: an empty page would clamp the position restored after a rotation to the top.
                Box(Modifier.fillMaxSize().verticalScroll(rememberScrollState()).padding(16.dp)) { Markdown(markdown) }
            }
        }
    }
}

@Composable
internal fun Note(text: String) = Text(text, color = MaterialTheme.colorScheme.onSurfaceVariant, modifier = Modifier.padding(16.dp))

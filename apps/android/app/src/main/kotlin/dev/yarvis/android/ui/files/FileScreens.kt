package dev.yarvis.android.ui.files

import android.view.inputmethod.EditorInfo
import androidx.activity.compose.BackHandler
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.ListItem
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.pulltorefresh.PullToRefreshBox
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.ExperimentalComposeUiApi
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.InterceptPlatformTextInput
import androidx.compose.ui.platform.PlatformTextInputInterceptor
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardCapitalization
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle

/** A repo's files, with a search. Tapping one opens it in the editor. */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun RepoFilesScreen(viewModel: RepoFilesViewModel, onOpen: (path: String) -> Unit, modifier: Modifier = Modifier) {
    val state by viewModel.state.collectAsStateWithLifecycle()
    Column(modifier.fillMaxSize().imePadding()) {
        OutlinedTextField(
            value = state.query,
            onValueChange = viewModel::search,
            label = { Text("Search, or type a path") },
            singleLine = true,
            keyboardOptions = KeyboardOptions(
                capitalization = KeyboardCapitalization.None,
                autoCorrectEnabled = false,
                imeAction = ImeAction.Search,
            ),
            modifier = Modifier.fillMaxWidth().padding(horizontal = 12.dp, vertical = 8.dp),
        )
        state.error?.let { Text(it, color = MaterialTheme.colorScheme.error, modifier = Modifier.padding(12.dp)) }
        PullToRefreshBox(isRefreshing = state.loading, onRefresh = viewModel::refresh, modifier = Modifier.weight(1f).fillMaxWidth()) {
            LazyColumn(Modifier.fillMaxSize(), contentPadding = PaddingValues(bottom = 24.dp)) {
                items(state.shown) { path ->
                    FileRow(path, onClick = { onOpen(path) })
                    HorizontalDivider()
                }
                state.typedPath?.let { path ->
                    item {
                        ListItem(
                            headlineContent = { Text("Open “$path”") },
                            supportingContent = { Text("For a file that isn't listed, such as one in an ignored folder") },
                            modifier = Modifier.clickable { onOpen(path) },
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun FileRow(path: String, onClick: () -> Unit) {
    val folder = path.substringBeforeLast('/', "")
    ListItem(
        headlineContent = { Text(fileName(path), fontFamily = FontFamily.Monospace, maxLines = 1, overflow = TextOverflow.Ellipsis) },
        supportingContent = if (folder.isEmpty()) null else ({ Text(folder, maxLines = 1, overflow = TextOverflow.StartEllipsis) }),
        modifier = Modifier.clickable(onClick = onClick),
    )
}

/** One file, open for editing. [onClose] leaves the page. */
@Composable
fun FileEditorScreen(viewModel: FileEditorViewModel, path: String, onClose: () -> Unit, modifier: Modifier = Modifier) {
    val state by viewModel.state.collectAsStateWithLifecycle()
    var pendingAction by remember { mutableStateOf<PendingAction?>(null) }
    // A running save counts too: the text may have been changed back to what was last saved.
    val unsettled = state.dirty || state.saving
    BackHandler(enabled = unsettled) { pendingAction = PendingAction.Leave }
    // Back was waiting for an answer, but a save or reload has left nothing unsaved, so leave
    // without one. A save that failed stays, so its error is seen.
    LaunchedEffect(unsettled) {
        if (pendingAction == PendingAction.Leave && !unsettled) {
            pendingAction = null
            if (state.error == null) onClose()
        }
    }

    Column(modifier.fillMaxSize().imePadding()) {
        Row(
            Modifier.fillMaxWidth().padding(horizontal = 12.dp, vertical = 4.dp),
            horizontalArrangement = Arrangement.spacedBy(8.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text(
                path,
                style = MaterialTheme.typography.bodySmall,
                fontFamily = FontFamily.Monospace,
                maxLines = 1,
                overflow = TextOverflow.StartEllipsis,
                modifier = Modifier.weight(1f),
            )
            if (state.editable) {
                TextButton(onClick = { pendingAction = PendingAction.Reload }, enabled = state.dirty && !state.busy) { Text("Revert") }
                Button(onClick = viewModel::save, enabled = state.dirty && !state.busy && !state.conflict) {
                    Text(if (state.saving) "Saving…" else "Save")
                }
            }
        }
        if (state.loading) LinearProgressIndicator(Modifier.fillMaxWidth())
        state.error?.let { Text(it, color = MaterialTheme.colorScheme.error, modifier = Modifier.padding(12.dp)) }
        if (state.conflict) ConflictBar(state.busy, onReload = { pendingAction = PendingAction.Reload }, onOverwrite = viewModel::overwrite)
        val file = state.file
        when {
            file == null -> if (!state.loading) TextButton(onClick = viewModel::reload) { Text("Try again") }
            !state.editable -> Text(
                unreadableText(file),
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                modifier = Modifier.padding(12.dp),
            )
            else -> UnlearnedInput {
                OutlinedTextField(
                    value = state.text,
                    onValueChange = viewModel::edit,
                    readOnly = state.loading,
                    textStyle = MaterialTheme.typography.bodyMedium.copy(fontFamily = FontFamily.Monospace),
                    keyboardOptions = KeyboardOptions(capitalization = KeyboardCapitalization.None, autoCorrectEnabled = false),
                    modifier = Modifier.weight(1f).fillMaxWidth().padding(horizontal = 8.dp, vertical = 4.dp)
                        .semantics { contentDescription = "Contents of $path" },
                )
            }
        }
    }

    pendingAction?.let { action ->
        AlertDialog(
            onDismissRequest = { pendingAction = null },
            title = { Text(if (action == PendingAction.Leave && state.saving) "Still saving" else "Discard your changes?") },
            text = {
                Text(
                    when {
                        action == PendingAction.Leave && state.saving -> "If you leave now, you won't see whether the save worked."
                        action == PendingAction.Leave -> "What you changed in ${fileName(path)} hasn't been saved."
                        else -> "${fileName(path)} will be read again, and what you changed is lost."
                    },
                )
            },
            confirmButton = {
                TextButton(onClick = {
                    pendingAction = null
                    if (action == PendingAction.Leave) onClose() else viewModel.reload()
                }) { Text(if (action == PendingAction.Leave && state.saving) "Leave" else "Discard") }
            },
            dismissButton = { TextButton(onClick = { pendingAction = null }) { Text("Keep editing") } },
        )
    }
}

/** Asks the keyboard not to learn what's typed in [content], since a file such as `.env` holds secrets. */
@OptIn(ExperimentalComposeUiApi::class)
@Composable
private fun UnlearnedInput(content: @Composable () -> Unit) {
    val interceptor = remember {
        PlatformTextInputInterceptor { request, next ->
            next.startInputMethod { attributes ->
                request.createInputConnection(attributes).also {
                    attributes.imeOptions = attributes.imeOptions or EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING
                }
            }
        }
    }
    InterceptPlatformTextInput(interceptor, content)
}

/** What the user asked to do, waiting on the confirmation dialog. */
private enum class PendingAction { Leave, Reload }

@Composable
private fun ConflictBar(busy: Boolean, onReload: () -> Unit, onOverwrite: () -> Unit) {
    Surface(color = MaterialTheme.colorScheme.errorContainer, modifier = Modifier.fillMaxWidth()) {
        Column(Modifier.padding(horizontal = 12.dp, vertical = 6.dp)) {
            Text("This file changed on disk since you opened it.", style = MaterialTheme.typography.bodyMedium)
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                TextButton(onClick = onReload, enabled = !busy) { Text("Reload from disk") }
                TextButton(onClick = onOverwrite, enabled = !busy) { Text("Overwrite") }
            }
        }
    }
}

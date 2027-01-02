package dev.yarvis.android.ui.files

import android.view.inputmethod.EditorInfo
import androidx.activity.compose.BackHandler
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowRight
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.ListItem
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.pulltorefresh.PullToRefreshBox
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.ExperimentalComposeUiApi
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.graphics.vector.path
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
import com.mikepenz.markdown.m3.Markdown
import com.mikepenz.markdown.model.rememberMarkdownState
import dev.yarvis.android.ui.artifacts.ModelLinks

/** A repo's folders and files. A search covers the whole repo, whichever folder is open. */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun RepoFilesScreen(viewModel: RepoFilesViewModel, repoName: String, onOpenFile: (path: String) -> Unit, modifier: Modifier = Modifier) {
    val state by viewModel.state.collectAsStateWithLifecycle()
    BackHandler(enabled = state.query.isNotEmpty() || state.folder.isNotEmpty()) { viewModel.back() }
    Column(modifier.fillMaxSize().imePadding()) {
        OutlinedTextField(
            value = state.query,
            onValueChange = viewModel::search,
            label = { Text("Search all files, or type a path") },
            singleLine = true,
            keyboardOptions = KeyboardOptions(
                capitalization = KeyboardCapitalization.None,
                autoCorrectEnabled = false,
                imeAction = ImeAction.Search,
            ),
            modifier = Modifier.fillMaxWidth().padding(horizontal = 12.dp, vertical = 8.dp),
        )
        if (!state.searching) Breadcrumbs(repoName, state.folder, onOpenFolder = viewModel::openFolder)
        state.error?.let { Text(it, color = MaterialTheme.colorScheme.error, modifier = Modifier.padding(12.dp)) }
        PullToRefreshBox(isRefreshing = state.loading, onRefresh = viewModel::refresh, modifier = Modifier.weight(1f).fillMaxWidth()) {
            key(state.listKey) {
                val scroll = rememberKeptScroll(viewModel, state.listKey)
                if (state.searching) {
                    SearchResults(state, scroll, onOpenFile)
                } else {
                    FolderList(state.contents, scroll, onOpenFolder = viewModel::openFolder, onOpenFile = onOpenFile)
                }
            }
        }
    }
}

/**
 * A list's scroll state, starting where the view model says it was left. The view model keeps
 * only the position, since a [LazyListState] holds on to the activity it was shown in.
 */
@Composable
private fun rememberKeptScroll(viewModel: RepoFilesViewModel, listKey: String): LazyListState {
    val scroll = remember(listKey) { viewModel.scrollPosition(listKey).let { LazyListState(it.index, it.offset) } }
    DisposableEffect(listKey) {
        onDispose {
            viewModel.keepScrollPosition(listKey, ScrollPosition(scroll.firstVisibleItemIndex, scroll.firstVisibleItemScrollOffset))
        }
    }
    return scroll
}

/** The way from the repo's root to [folder]. Tapping a name goes there. */
@Composable
private fun Breadcrumbs(repoName: String, folder: String, onOpenFolder: (path: String) -> Unit) {
    val scroll = rememberScrollState()
    // The open folder is at the end, so a long trail shows that end first.
    LaunchedEffect(folder, scroll.maxValue) { scroll.scrollTo(scroll.maxValue) }
    Row(Modifier.fillMaxWidth().horizontalScroll(scroll).padding(horizontal = 4.dp), verticalAlignment = Alignment.CenterVertically) {
        Crumb(repoName, open = folder.isEmpty(), onClick = { onOpenFolder("") })
        for (path in folderTrail(folder)) {
            Icon(Icons.AutoMirrored.Filled.KeyboardArrowRight, contentDescription = null, tint = MaterialTheme.colorScheme.onSurfaceVariant)
            Crumb(fileName(path), open = path == folder, onClick = { onOpenFolder(path) })
        }
    }
}

@Composable
private fun Crumb(name: String, open: Boolean, onClick: () -> Unit) {
    if (open) {
        // As tall as the buttons beside it, so the row keeps its height at the root.
        Box(Modifier.heightIn(min = 48.dp).padding(horizontal = 8.dp), contentAlignment = Alignment.Center) {
            Text(name, style = MaterialTheme.typography.labelLarge, maxLines = 1)
        }
    } else {
        TextButton(onClick = onClick, contentPadding = PaddingValues(horizontal = 8.dp)) { Text(name, maxLines = 1) }
    }
}

@Composable
private fun FolderList(
    contents: FolderContents,
    scroll: LazyListState,
    onOpenFolder: (path: String) -> Unit,
    onOpenFile: (path: String) -> Unit,
) {
    LazyColumn(Modifier.fillMaxSize(), state = scroll, contentPadding = PaddingValues(bottom = 24.dp)) {
        items(contents.folders) { path ->
            ListItem(
                leadingContent = { Icon(FolderIcon, contentDescription = "Folder", tint = MaterialTheme.colorScheme.primary) },
                headlineContent = { EntryName(path) },
                trailingContent = { Icon(Icons.AutoMirrored.Filled.KeyboardArrowRight, contentDescription = null) },
                modifier = Modifier.clickable { onOpenFolder(path) },
            )
            HorizontalDivider()
        }
        items(contents.files) { path ->
            ListItem(
                // Lines the names up with the folders'.
                leadingContent = { Spacer(Modifier.size(24.dp)) },
                headlineContent = { EntryName(path) },
                modifier = Modifier.clickable { onOpenFile(path) },
            )
            HorizontalDivider()
        }
    }
}

@Composable
private fun SearchResults(state: RepoFilesState, scroll: LazyListState, onOpenFile: (path: String) -> Unit) {
    LazyColumn(Modifier.fillMaxSize(), state = scroll, contentPadding = PaddingValues(bottom = 24.dp)) {
        items(state.matches) { path ->
            val folder = parentFolder(path)
            ListItem(
                headlineContent = { EntryName(path) },
                supportingContent = if (folder.isEmpty()) null else ({ Text(folder, maxLines = 1, overflow = TextOverflow.StartEllipsis) }),
                modifier = Modifier.clickable { onOpenFile(path) },
            )
            HorizontalDivider()
        }
        state.typedPath?.let { path ->
            item {
                ListItem(
                    headlineContent = { Text("Open “$path”") },
                    supportingContent = { Text("For a file that isn't listed, such as one in an ignored folder") },
                    modifier = Modifier.clickable { onOpenFile(path) },
                )
            }
        }
    }
}

@Composable
private fun EntryName(path: String) =
    Text(fileName(path), fontFamily = FontFamily.Monospace, maxLines = 1, overflow = TextOverflow.Ellipsis)

/** A folder, drawn here because material-icons-core lacks one. */
private val FolderIcon: ImageVector by lazy {
    ImageVector.Builder(name = "Folder", defaultWidth = 24.dp, defaultHeight = 24.dp, viewportWidth = 24f, viewportHeight = 24f)
        .path(fill = SolidColor(Color.Black)) {
            moveTo(3f, 5f)
            horizontalLineToRelative(7f)
            lineToRelative(2f, 2f)
            horizontalLineToRelative(9f)
            verticalLineToRelative(12f)
            horizontalLineTo(3f)
            close()
        }
        .build()
}

/** One file, open for editing. [onClose] leaves the page. */
@Composable
fun FileEditorScreen(viewModel: FileEditorViewModel, path: String, onClose: () -> Unit, modifier: Modifier = Modifier) {
    val state by viewModel.state.collectAsStateWithLifecycle()
    var pendingAction by remember { mutableStateOf<PendingAction?>(null) }
    var preview by rememberSaveable(path) { mutableStateOf(false) }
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
                if (isMarkdownPath(path)) TextButton(onClick = { preview = !preview }) { Text(if (preview) "Edit" else "Preview") }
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
            preview -> MarkdownFile(state.text, Modifier.weight(1f))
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

/** A markdown file, rendered. Anyone may have written it, so a link shows its address and asks before it opens. */
@Composable
private fun MarkdownFile(text: String, modifier: Modifier) {
    Box(modifier.fillMaxWidth().verticalScroll(rememberScrollState()).padding(horizontal = 16.dp, vertical = 8.dp)) {
        if (text.isBlank()) {
            Text("This file is empty.", color = MaterialTheme.colorScheme.onSurfaceVariant)
        } else {
            ModelLinks(untrusted = true, onOpenArtifact = null) { Markdown(rememberMarkdownState(text, retainState = true)) }
        }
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

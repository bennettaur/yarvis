package dev.yarvis.android.ui.artifacts

import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Delete
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Checkbox
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.ListItem
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.pulltorefresh.PullToRefreshBox
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.LifecycleResumeEffect
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dev.yarvis.android.api.ArtifactSummary

internal val Amber = Color(0xFFC08A00)

/** Every artifact, to open or delete. */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun ArtifactsScreen(viewModel: ArtifactsViewModel, onOpen: (id: String) -> Unit, modifier: Modifier = Modifier) {
    val state by viewModel.state.collectAsStateWithLifecycle()
    LifecycleResumeEffect(viewModel) {
        viewModel.refresh()
        onPauseOrDispose { }
    }
    val artifacts = state.artifacts
    Column(modifier.fillMaxSize()) {
        ArtifactErrors(state, onDismiss = viewModel::dismissActionError)
        PullToRefreshBox(
            isRefreshing = state.refreshing && !state.loading,
            onRefresh = viewModel::refresh,
            modifier = Modifier.weight(1f).fillMaxWidth(),
        ) {
            LazyColumn(Modifier.fillMaxSize(), contentPadding = PaddingValues(bottom = 24.dp)) {
                item(key = "about") {
                    Text(
                        "Documents the assistant wrote: briefs, reports and its own notes.",
                        style = MaterialTheme.typography.bodyMedium,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                        modifier = Modifier.padding(16.dp),
                    )
                }
                if (state.loading) {
                    item(key = "loading") {
                        Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                            LinearProgressIndicator(Modifier.fillMaxWidth())
                            Text("Loading artifacts…", color = MaterialTheme.colorScheme.onSurfaceVariant)
                        }
                    }
                } else if (artifacts != null && artifacts.isEmpty()) {
                    item(key = "empty") {
                        Text(
                            "The assistant hasn't written anything yet.",
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                            modifier = Modifier.padding(horizontal = 16.dp),
                        )
                    }
                } else if (artifacts != null) {
                    item(key = "selection") { SelectionRow(state, viewModel) }
                    items(artifacts, key = { it.id }) { artifact ->
                        ArtifactRow(
                            artifact,
                            ticked = artifact.id in state.ticked,
                            enabled = !state.deleting,
                            onOpen = { onOpen(artifact.id) },
                            onTick = { viewModel.toggle(artifact.id) },
                            onDelete = { viewModel.askToDelete(artifact) },
                        )
                        HorizontalDivider()
                    }
                }
            }
        }
    }
    state.pendingDelete?.let { DeleteDialog(it, onDelete = viewModel::confirmDelete, onDismiss = viewModel::cancelDelete) }
}

/** Above the list rather than in it, so a failure shows however far down the user has scrolled. */
@Composable
private fun ArtifactErrors(state: ArtifactsState, onDismiss: () -> Unit) {
    state.loadError?.let { Text(it, color = MaterialTheme.colorScheme.error, modifier = Modifier.padding(horizontal = 16.dp, vertical = 8.dp)) }
    state.actionError?.let { error ->
        Row(Modifier.fillMaxWidth().padding(horizontal = 16.dp), verticalAlignment = Alignment.CenterVertically) {
            Text(error, color = MaterialTheme.colorScheme.error, modifier = Modifier.weight(1f))
            TextButton(onClick = onDismiss) { Text("OK") }
        }
    }
}

@Composable
private fun SelectionRow(state: ArtifactsState, viewModel: ArtifactsViewModel) {
    val count = state.selected.size
    Row(Modifier.fillMaxWidth().padding(horizontal = 16.dp), verticalAlignment = Alignment.CenterVertically) {
        Checkbox(
            checked = state.allSelected,
            onCheckedChange = { viewModel.toggleAll() },
            enabled = !state.deleting,
            modifier = Modifier.semantics { contentDescription = "Select all artifacts" },
        )
        Text(
            if (count == 0) "Select to delete several" else "$count selected",
            style = MaterialTheme.typography.bodyMedium,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            modifier = Modifier.weight(1f),
        )
        if (count > 0) {
            TextButton(onClick = viewModel::askToDeleteSelected, enabled = !state.deleting) {
                Text("Delete selected", color = MaterialTheme.colorScheme.error)
            }
        }
    }
}

@Composable
private fun ArtifactRow(
    artifact: ArtifactSummary,
    ticked: Boolean,
    enabled: Boolean,
    onOpen: () -> Unit,
    onTick: () -> Unit,
    onDelete: () -> Unit,
) {
    ListItem(
        headlineContent = { Text(artifact.title, maxLines = 2, overflow = TextOverflow.Ellipsis) },
        supportingContent = {
            Text(
                buildAnnotatedString {
                    append("${writerLabel(artifact.createdBy)} · ${artifactTime(artifact.updatedAt)}")
                    if (artifact.untrusted) withStyle(SpanStyle(color = Amber)) { append(" · untrusted") }
                },
            )
        },
        leadingContent = {
            Checkbox(
                checked = ticked,
                onCheckedChange = { onTick() },
                enabled = enabled,
                modifier = Modifier.semantics { contentDescription = "Select ${artifact.title}" },
            )
        },
        trailingContent = {
            IconButton(onClick = onDelete, enabled = enabled) {
                Icon(Icons.Filled.Delete, contentDescription = "Delete ${artifact.title}")
            }
        },
        modifier = Modifier.clickable(onClick = onOpen),
    )
}

@Composable
private fun DeleteDialog(deletion: ArtifactDeletion, onDelete: () -> Unit, onDismiss: () -> Unit) {
    val title = deletion.title
    val count = deletion.ids.size
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text(if (title != null) "Delete this artifact?" else "Delete $count for good?") },
        text = { Text(if (title != null) "“${title.take(140)}”\n\nThis can't be undone." else "This can't be undone.") },
        confirmButton = {
            TextButton(onClick = onDelete) {
                Text(if (title != null) "Delete" else "Delete $count", color = MaterialTheme.colorScheme.error)
            }
        },
        dismissButton = { TextButton(onClick = onDismiss) { Text("Cancel") } },
    )
}

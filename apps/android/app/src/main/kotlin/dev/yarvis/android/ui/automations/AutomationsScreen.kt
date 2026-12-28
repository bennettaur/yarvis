package dev.yarvis.android.ui.automations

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
import androidx.compose.foundation.lazy.LazyListScope
import androidx.compose.foundation.lazy.items
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Close
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.pulltorefresh.PullToRefreshBox
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.repeatOnLifecycle
import dev.yarvis.android.api.BuiltInJob
import dev.yarvis.android.ui.Amber
import dev.yarvis.android.ui.headsdown.Emerald
import dev.yarvis.android.ui.headsdown.ErrorText
import dev.yarvis.android.ui.headsdown.Note
import dev.yarvis.android.ui.headsdown.PageBox
import dev.yarvis.android.ui.headsdown.WorkspaceLinks
import dev.yarvis.android.ui.headsdown.muted
import dev.yarvis.android.ui.headsdown.pageItem

/** Everything that runs without the user, soonest first. What the user opens covers the list. */
@Composable
fun AutomationsScreen(
    viewModel: AutomationsViewModel,
    onOpenHeadsDown: () -> Unit,
    onOpenWorkspace: (id: String, name: String) -> Unit,
    onOpenArtifact: (id: String) -> Unit,
    modifier: Modifier = Modifier,
) {
    val page by viewModel.state.collectAsStateWithLifecycle()
    val lifecycle = LocalLifecycleOwner.current
    LaunchedEffect(viewModel, lifecycle) { lifecycle.repeatOnLifecycle(Lifecycle.State.RESUMED) { viewModel.follow() } }

    val rows = remember(page.jobs, page.routines, page.streams, page.tasks, page.headsDown, page.workspaceNames, page.startedHere, page.readAt) {
        buildAutomations(page)
    }
    val links = remember(page.workspaceNames) { WorkspaceLinks(page.workspaceNames, onOpenArtifact, onOpenWorkspace) }
    val pane = page.pane
    // A chat task that ran, or a watch that ended, takes its details away with it.
    val openKey = when (pane) {
        is Pane.Details -> pane.key
        is Pane.Job -> jobKey(pane.id)
        else -> null
    }
    val open = openKey?.let { key -> rows.find { it.key == key } }

    Column(modifier.fillMaxSize().imePadding()) {
        if (pane != null && (pane !is Pane.Details || open != null)) {
            AutomationPane(page, pane, open, links, viewModel)
        } else {
            AutomationRows(page, rows, onOpenHeadsDown, viewModel)
        }
    }
    page.confirmingCancel?.let { CancelDialog(it, viewModel) }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun AutomationRows(page: AutomationsPage, rows: List<AutomationRow>, onOpenHeadsDown: () -> Unit, viewModel: AutomationsViewModel) {
    val shown = remember(rows, page.query) { rows.filter { matchesSearch(it, page.query) } }
    val (on, off) = remember(shown) { shown.partition { it.on } }
    var offOpen by rememberSaveable { mutableStateOf(false) }
    var builtInOpen by rememberSaveable { mutableStateOf(false) }

    Row(Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 8.dp), Arrangement.spacedBy(8.dp), Alignment.CenterVertically) {
        OutlinedTextField(
            value = page.query,
            onValueChange = viewModel::setQuery,
            placeholder = { Text("Search automations") },
            singleLine = true,
            modifier = Modifier.weight(1f),
        )
        Button(onClick = viewModel::openNew) { Text("New") }
    }
    page.error?.let { error ->
        Row(Modifier.padding(start = 16.dp, end = 8.dp), verticalAlignment = Alignment.CenterVertically) {
            ErrorText(error, Modifier.weight(1f))
            TextButton(onClick = viewModel::clearError) { Text("Dismiss") }
        }
    }
    PullToRefreshBox(isRefreshing = page.refreshing, onRefresh = viewModel::pullToRefresh, modifier = Modifier.fillMaxSize()) {
        LazyColumn(Modifier.fillMaxSize(), contentPadding = PaddingValues(bottom = 24.dp)) {
            notes(page, rows, shown, onOpenHeadsDown)
            items(on, key = { it.key }) { PageBox { RowCard(it, page, viewModel) } }
            if (off.isNotEmpty()) {
                // A search opens it, since what matches may be in there.
                val open = offOpen || page.query.isNotBlank()
                pageItem("off") { FoldLine("Off (${off.size})", open) { offOpen = !offOpen } }
                if (open) {
                    if (off.any(::shipsOff)) {
                        pageItem("off-note") {
                            Note(
                                "Most shipped routines start off because they need setup or reach other people. " +
                                    "Open one to read what it needs before you turn it on.",
                            )
                        }
                    }
                    items(off, key = { it.key }) { PageBox { RowCard(it, page, viewModel) } }
                }
            }
            page.routines?.let { routines ->
                pageItem("routine-files") {
                    routines.problems.forEach { ErrorText("${it.path}: ${it.message}") }
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        Note("Routines are files in ${routines.userDir}.", Modifier.weight(1f))
                        TextButton(enabled = AutomationsViewModel.ROUTINE_FILES !in page.busy, onClick = viewModel::reloadRoutineFiles) {
                            Text("Reload files")
                        }
                    }
                }
            }
            builtInJobs(page, builtInOpen, viewModel) { builtInOpen = !builtInOpen }
        }
    }
}

private fun shipsOff(row: AutomationRow): Boolean = (row.source as? AutomationSource.Routine)?.let { shipsOff(it.routine) } == true

/** What couldn't be loaded, and why the list is short or won't run. */
private fun LazyListScope.notes(page: AutomationsPage, rows: List<AutomationRow>, shown: List<AutomationRow>, onOpenHeadsDown: () -> Unit) {
    val loading = AutomationList.entries.any { !page.answered(it) }
    items(page.loadErrors.toList(), key = { (list, _) -> "error:$list" }) { (list, error) ->
        PageBox { ErrorText("Couldn't load ${list.what}: $error") }
    }
    if (page.headsDown != null && page.headsDown.run == null && shown.any { it.on && needsPass(it) }) {
        pageItem("heads-down-off") {
            Note("Heads down is off, so routines and watches won't run.", color = Amber)
            TextButton(onClick = onOpenHeadsDown) { Text("Open Heads down") }
        }
    }
    when {
        loading -> pageItem("loading") { Note("Loading…") }
        rows.isEmpty() && page.loadErrors.isEmpty() -> pageItem("empty") { Note("Nothing is scheduled yet.") }
        rows.isNotEmpty() && shown.isEmpty() -> pageItem("no-match") { Note("Nothing matches your search.") }
    }
}

@Composable
private fun FoldLine(label: String, open: Boolean, onToggle: () -> Unit) = Note(
    (if (open) "▾ " else "▸ ") + label,
    Modifier.fillMaxWidth().clickable(onClickLabel = if (open) "Hide" else "Show", onClick = onToggle).padding(vertical = 12.dp),
)

@Composable
private fun RowCard(row: AutomationRow, page: AutomationsPage, viewModel: AutomationsViewModel) {
    val busy = row.key in page.busy
    Card(Modifier.fillMaxWidth()) {
        Row(Modifier.padding(horizontal = 12.dp, vertical = 8.dp), Arrangement.spacedBy(12.dp), Alignment.CenterVertically) {
            if (row.source !is AutomationSource.Task) {
                Switch(
                    checked = row.on,
                    onCheckedChange = { viewModel.toggle(row) },
                    enabled = !busy,
                    modifier = Modifier.semantics { contentDescription = "${row.title} is on" },
                )
            }
            Column(Modifier.weight(1f).clickable(enabled = !busy || row.source !is AutomationSource.Job) { viewModel.open(row) }) {
                Text(row.title, style = MaterialTheme.typography.titleSmall)
                Note(listOf(row.label, row.next).filter { it.isNotEmpty() }.joinToString(" · "))
                if (shipsOff(row)) Note((row.source as AutomationSource.Routine).routine.description)
                row.result?.let { result ->
                    Text(
                        result.text,
                        style = MaterialTheme.typography.bodySmall,
                        color = when (result.tone) {
                            ResultTone.Ok -> Emerald
                            ResultTone.Error -> MaterialTheme.colorScheme.error
                            ResultTone.Running -> Amber
                            ResultTone.Plain -> muted
                        },
                        maxLines = 2,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
            }
            cancelActionOf(row.source)?.let { action ->
                IconButton(enabled = !busy, onClick = { viewModel.askToCancel(row) }) {
                    Icon(Icons.Filled.Close, contentDescription = "${action.label} ${row.title}")
                }
            }
        }
    }
}

@Composable
private fun CancelDialog(row: AutomationRow, viewModel: AutomationsViewModel) {
    val action = cancelActionOf(row.source) ?: return
    AlertDialog(
        onDismissRequest = viewModel::keepRow,
        title = { Text("${action.label} “${row.title}”?") },
        text = { Text(action.body) },
        confirmButton = {
            // "Cancel" alone would read as closing the dialog.
            val label = if (action.label == "Cancel") "Cancel it" else action.label
            TextButton(onClick = viewModel::confirmCancel) { Text(label, color = MaterialTheme.colorScheme.error) }
        },
        dismissButton = { TextButton(onClick = viewModel::keepRow) { Text(action.keep) } },
    )
}

/** The jobs Yarvis ships as code, folded, since they need the user only when one fails. */
private fun LazyListScope.builtInJobs(page: AutomationsPage, open: Boolean, viewModel: AutomationsViewModel, onToggle: () -> Unit) {
    val jobs = page.builtIn
    if (jobs.isNullOrEmpty()) return
    pageItem("built-in") {
        FoldLine(builtInHeading(jobs), open, onToggle)
        if (open) page.builtInOutcome?.let { Note(it) }
    }
    if (open) items(jobs, key = { AutomationsViewModel.builtInKey(it.name) }) { PageBox { BuiltInRow(it, page, viewModel) } }
}

@Composable
private fun BuiltInRow(job: BuiltInJob, page: AutomationsPage, viewModel: AutomationsViewModel) {
    val starting = AutomationsViewModel.builtInKey(job.name) in page.busy
    Row(verticalAlignment = Alignment.CenterVertically) {
        Column(Modifier.weight(1f)) {
            Text(job.name, style = MaterialTheme.typography.bodyMedium)
            Note(job.description)
            Note(describeBuiltIn(job))
            Note(builtInResult(job), color = if (job.lastStatus == "error") MaterialTheme.colorScheme.error else muted)
            job.lastError?.let { ErrorText(it) }
        }
        TextButton(enabled = !starting && !job.running, onClick = { viewModel.runBuiltIn(job) }) { Text(if (starting) "Running…" else "Run now") }
    }
}

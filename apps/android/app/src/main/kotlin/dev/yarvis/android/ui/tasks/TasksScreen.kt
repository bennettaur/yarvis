package dev.yarvis.android.ui.tasks

import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListScope
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.MoreVert
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.Checkbox
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.FilterChip
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.pulltorefresh.PullToRefreshBox
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.style.TextDecoration
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.LifecycleResumeEffect
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dev.yarvis.android.api.TaskOwner
import dev.yarvis.android.api.TaskScope
import dev.yarvis.android.api.UserTask

private val Amber = Color(0xFFC08A00)
private val Indigo = Color(0xFF6366F1)

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun TasksScreen(
    viewModel: TasksViewModel,
    onNewWorkspace: (task: UserTask, startWork: Boolean) -> Unit,
    modifier: Modifier = Modifier,
) {
    val state by viewModel.state.collectAsStateWithLifecycle()
    LifecycleResumeEffect(viewModel) {
        viewModel.refresh()
        onPauseOrDispose { }
    }
    val today = taskToday()
    val sections = remember(state.filter, state.open, state.done, today) {
        taskSections(state.filter, state.open.orEmpty(), state.done, today)
    }
    Column(modifier.fillMaxSize().imePadding()) {
        TaskErrors(state, onDismiss = viewModel::dismissActionError)
        PullToRefreshBox(
            isRefreshing = state.refreshing && !state.loading,
            onRefresh = viewModel::refresh,
            modifier = Modifier.weight(1f).fillMaxWidth(),
        ) {
            LazyColumn(Modifier.fillMaxSize(), contentPadding = PaddingValues(bottom = 24.dp)) {
                item(key = "filter") { OwnerFilters(state.filter, viewModel::setFilter) }
                if (TaskOwner.User in state.filter.owners) item(key = "add") { AddForm(state, viewModel) }
                if (state.loading) {
                    item(key = "loading") {
                        Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                            LinearProgressIndicator(Modifier.fillMaxWidth())
                            Text("Loading tasks…", color = MaterialTheme.colorScheme.onSurfaceVariant)
                        }
                    }
                } else {
                    for (section in sections) taskSection(section, today, state.changing, viewModel, onNewWorkspace)
                }
            }
        }
    }
    state.pendingDelete?.let { DeleteTaskDialog(it, onDelete = viewModel::confirmDelete, onDismiss = viewModel::cancelDelete) }
}

/** Above the list rather than in it, so a failure shows however far down the user has scrolled. */
@Composable
private fun TaskErrors(state: TasksState, onDismiss: () -> Unit) {
    state.loadError?.let { Text(it, color = MaterialTheme.colorScheme.error, modifier = Modifier.padding(horizontal = 16.dp, vertical = 8.dp)) }
    state.actionError?.let { error ->
        Row(Modifier.fillMaxWidth().padding(horizontal = 16.dp), verticalAlignment = Alignment.CenterVertically) {
            Text(error, color = MaterialTheme.colorScheme.error, modifier = Modifier.weight(1f))
            TextButton(onClick = onDismiss) { Text("OK") }
        }
    }
}

@Composable
private fun OwnerFilters(selected: OwnerFilter, onSelect: (OwnerFilter) -> Unit) {
    Row(
        Modifier.padding(horizontal = 16.dp).semantics { contentDescription = "Whose tasks" },
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        for (filter in OwnerFilter.entries) {
            FilterChip(selected = filter == selected, onClick = { onSelect(filter) }, label = { Text(filter.label) })
        }
    }
}

@Composable
private fun AddForm(state: TasksState, viewModel: TasksViewModel) {
    Column(Modifier.padding(horizontal = 16.dp, vertical = 8.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
        OutlinedTextField(
            value = state.newTitle,
            onValueChange = { viewModel.setNewTitle(it) },
            placeholder = { Text("Add a task...") },
            singleLine = true,
            keyboardOptions = KeyboardOptions(imeAction = ImeAction.Done),
            keyboardActions = KeyboardActions(onDone = { viewModel.add() }),
            modifier = Modifier.fillMaxWidth().semantics { contentDescription = "New task" },
        )
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalAlignment = Alignment.CenterVertically) {
            ScopeChoice(state.newScope) { viewModel.setNewScope(it) }
            Button(onClick = viewModel::add, enabled = !state.adding) { Text("Add") }
        }
    }
}

@Composable
private fun ScopeChoice(scope: TaskScope, onChoose: (TaskScope) -> Unit) {
    var open by remember { mutableStateOf(false) }
    Box {
        OutlinedButton(onClick = { open = true }, modifier = Modifier.semantics { contentDescription = "Task scope: ${scopeLabel(scope)}" }) {
            Text(scopeLabel(scope))
        }
        DropdownMenu(expanded = open, onDismissRequest = { open = false }) {
            for (choice in TaskScope.entries) {
                DropdownMenuItem(text = { Text(scopeLabel(choice)) }, onClick = {
                    open = false
                    onChoose(choice)
                })
            }
        }
    }
}

private fun scopeLabel(scope: TaskScope): String = when (scope) {
    TaskScope.Daily -> "Today"
    TaskScope.Weekly -> "This week"
}

private fun LazyListScope.taskSection(
    section: TaskSection,
    today: String,
    changing: Set<String>,
    viewModel: TasksViewModel,
    onNewWorkspace: (task: UserTask, startWork: Boolean) -> Unit,
) {
    item(key = "section:${section.title}") { SectionHeader(section) }
    if (section.tasks.isEmpty()) {
        item(key = "empty:${section.title}") {
            Text("Nothing here yet.", color = MaterialTheme.colorScheme.onSurfaceVariant, modifier = Modifier.padding(16.dp))
        }
    }
    // Keyed by section too: open and done tasks load separately, so one finished in
    // between can be in both, and a repeated key crashes the list.
    items(section.tasks, key = { "${section.title}:${it.id}" }) { task ->
        TaskRow(
            task = task,
            today = today,
            showOwner = section.showOwner,
            changing = task.id in changing,
            onToggleDone = { viewModel.toggleDone(task) },
            onNewWorkspace = { startWork -> onNewWorkspace(task, startWork) },
            onDelete = { viewModel.askToDelete(task) },
        )
        HorizontalDivider()
    }
}

@Composable
private fun SectionHeader(section: TaskSection) {
    val accent = when (section.accent) {
        SectionAccent.Indigo -> Indigo
        SectionAccent.Violet -> Color(0xFF8B5CF6)
        SectionAccent.Emerald -> Color(0xFF10B981)
        SectionAccent.Zinc -> MaterialTheme.colorScheme.outline
    }
    Row(
        Modifier.fillMaxWidth().padding(start = 16.dp, end = 16.dp, top = 20.dp, bottom = 8.dp),
        horizontalArrangement = Arrangement.spacedBy(12.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Box(Modifier.size(width = 4.dp, height = 20.dp).background(accent, MaterialTheme.shapes.small))
        Column(Modifier.weight(1f)) {
            Text(section.title, style = MaterialTheme.typography.titleSmall)
            section.caption?.let {
                Text(it, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
            }
        }
        Chip("${section.tasks.size}", MaterialTheme.colorScheme.onSurfaceVariant)
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun TaskRow(
    task: UserTask,
    today: String,
    showOwner: Boolean,
    changing: Boolean,
    onToggleDone: () -> Unit,
    onNewWorkspace: (startWork: Boolean) -> Unit,
    onDelete: () -> Unit,
) {
    val muted = MaterialTheme.colorScheme.onSurfaceVariant
    Row(Modifier.fillMaxWidth().padding(horizontal = 4.dp, vertical = 4.dp)) {
        Checkbox(
            checked = task.isDone,
            onCheckedChange = { onToggleDone() },
            enabled = !changing,
            modifier = Modifier.semantics { contentDescription = "${if (task.isDone) "Reopen task" else "Mark complete"}: ${task.title}" },
        )
        Column(Modifier.weight(1f).padding(vertical = 12.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
            Text(
                task.title,
                color = if (task.isDone) muted else Color.Unspecified,
                textDecoration = if (task.isDone) TextDecoration.LineThrough else null,
            )
            TaskDetails(task)
            FlowRow(horizontalArrangement = Arrangement.spacedBy(6.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                if (showOwner) Chip(if (task.owner == TaskOwner.Yarvis) "Yarvis" else "Mine", muted)
                task.stage?.let { Chip(stageLabel(it), stageColor(it)) }
                task.targetDate?.let { target ->
                    val tint = when {
                        !task.isDone && isOverdue(target, today) -> MaterialTheme.colorScheme.error
                        target == today -> Indigo
                        else -> muted
                    }
                    Chip(describeTaskDate(target, today), tint)
                }
            }
        }
        TaskMenu(task, changing, onNewWorkspace, onDelete)
    }
}

/** The line under a title, and the last few notes of its progress log. Tapping it shows notes that were cut short. */
@Composable
private fun TaskDetails(task: UserTask) {
    var expanded by remember { mutableStateOf(false) }
    val muted = MaterialTheme.colorScheme.onSurfaceVariant
    val notes = shownNotes(task)
    val rest = listOfNotNull(task.dueAt?.let { "due ${shortDate(it)}" }, reporterLabel(task), notes)
    val priorityColor = when (task.priority) {
        "urgent" -> MaterialTheme.colorScheme.error
        "high" -> Amber
        else -> muted
    }
    val line = buildAnnotatedString {
        task.priority?.let { withStyle(SpanStyle(color = priorityColor)) { append(it) } }
        for (part in rest) {
            if (length > 0) append(" · ")
            append(part)
        }
    }
    if (line.isNotEmpty()) {
        Text(
            line,
            style = MaterialTheme.typography.bodySmall,
            color = muted,
            maxLines = if (expanded) Int.MAX_VALUE else 2,
            overflow = TextOverflow.Ellipsis,
            modifier = if (notes == null) {
                Modifier
            } else {
                Modifier.clickable(onClickLabel = if (expanded) "Show less" else "Show more") { expanded = !expanded }
            },
        )
    }
    for (note in recentProgress(task)) {
        Text("${shortDate(note.at)} — ${note.text}", style = MaterialTheme.typography.bodySmall, color = muted)
    }
}

@Composable
private fun TaskMenu(task: UserTask, changing: Boolean, onNewWorkspace: (startWork: Boolean) -> Unit, onDelete: () -> Unit) {
    var open by remember { mutableStateOf(false) }
    Box {
        IconButton(onClick = { open = true }) { Icon(Icons.Filled.MoreVert, contentDescription = "Actions for ${task.title}") }
        DropdownMenu(expanded = open, onDismissRequest = { open = false }) {
            if (canWorkOn(task)) {
                DropdownMenuItem(text = { Text("Create workspace") }, onClick = {
                    open = false
                    onNewWorkspace(false)
                })
                DropdownMenuItem(text = { Text("Start work") }, onClick = {
                    open = false
                    onNewWorkspace(true)
                })
            }
            DropdownMenuItem(text = { Text("Delete task", color = MaterialTheme.colorScheme.error) }, enabled = !changing, onClick = {
                open = false
                onDelete()
            })
        }
    }
}

@Composable
private fun stageColor(stage: String): Color = when (stage) {
    "in_progress" -> Indigo
    "blocked" -> Amber
    else -> MaterialTheme.colorScheme.onSurfaceVariant
}

@Composable
private fun Chip(text: String, tint: Color) {
    Surface(color = tint.copy(alpha = 0.15f), contentColor = tint, shape = MaterialTheme.shapes.small) {
        Text(text, style = MaterialTheme.typography.labelSmall, modifier = Modifier.padding(horizontal = 6.dp, vertical = 2.dp))
    }
}

@Composable
private fun DeleteTaskDialog(task: UserTask, onDelete: () -> Unit, onDismiss: () -> Unit) {
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text("Delete this task?") },
        text = { Text("“${task.title.take(140)}”\n\nThis can't be undone.") },
        confirmButton = { TextButton(onClick = onDelete) { Text("Delete", color = MaterialTheme.colorScheme.error) } },
        dismissButton = { TextButton(onClick = onDismiss) { Text("Cancel") } },
    )
}

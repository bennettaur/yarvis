package dev.yarvis.android.ui.automations

import androidx.activity.compose.BackHandler
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.FilterChip
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.SuggestionChip
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import dev.yarvis.android.api.ChatTask
import dev.yarvis.android.api.JobTarget
import dev.yarvis.android.api.ScheduledJobInput
import dev.yarvis.android.api.Specialist
import dev.yarvis.android.api.WorkStream
import dev.yarvis.android.ui.Amber
import dev.yarvis.android.ui.factory.showInvisible
import dev.yarvis.android.ui.headsdown.CodeBlock
import dev.yarvis.android.ui.headsdown.Dropdown
import dev.yarvis.android.ui.headsdown.ErrorText
import dev.yarvis.android.ui.headsdown.Foldable
import dev.yarvis.android.ui.headsdown.MentionText
import dev.yarvis.android.ui.headsdown.Note
import dev.yarvis.android.ui.headsdown.StreamLink
import dev.yarvis.android.ui.headsdown.SwitchRow
import dev.yarvis.android.ui.headsdown.WorkspaceLinks

/** What the user opened, in place of the list. [row] is its row in the list. */
@OptIn(ExperimentalLayoutApi::class)
@Composable
internal fun AutomationPane(page: AutomationsPage, pane: Pane, row: AutomationRow?, links: WorkspaceLinks, viewModel: AutomationsViewModel) {
    BackHandler(onBack = viewModel::requestClose)
    Column(
        Modifier.fillMaxSize().verticalScroll(rememberScrollState()).padding(16.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        when (pane) {
            is Pane.Details -> if (row != null) RowDetails(row, page, links, viewModel)
            is Pane.New -> {
                FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    for (kind in NewKind.entries) {
                        FilterChip(selected = pane.kind == kind, onClick = { viewModel.edit(pane.copy(kind = kind)) }, label = { Text(kind.label) })
                    }
                }
                Note(pane.kind.hint)
                when (pane.kind) {
                    NewKind.Job -> JobFields(pane.job, page.specialists) { viewModel.edit(pane.copy(job = it)) }
                    NewKind.Routine -> RoutineFields(pane.routine) { viewModel.edit(pane.copy(routine = it)) }
                    NewKind.Watch -> WatchFields(pane.watch) { viewModel.edit(pane.copy(watch = it)) }
                }
                when (pane.kind) {
                    NewKind.Job -> FormButtons("Create job", canSaveJob(pane.job), page, viewModel)
                    NewKind.Routine -> FormButtons("Save routine", pane.routine.ready, page, viewModel)
                    NewKind.Watch -> FormButtons("Start watching", pane.watch.ready, page, viewModel)
                }
            }
            is Pane.Job -> {
                JobFields(pane.draft, page.specialists) { viewModel.edit(pane.copy(draft = it)) }
                ErrorText(page.error)
                FormButtons("Save changes", canSaveJob(pane.draft) && jobKey(pane.id) !in page.busy, page, viewModel) {
                    if (row != null) TextButton(enabled = row.key !in page.busy, onClick = { viewModel.askToCancel(row) }) { Text("Delete") }
                }
                HorizontalDivider()
                RunHistory(pane, page, viewModel)
            }
        }
    }
    if (page.confirmingDiscard) {
        AlertDialog(
            onDismissRequest = viewModel::keepEditing,
            title = { Text("Discard your changes?") },
            text = { Text("What you typed here isn't saved.") },
            confirmButton = { TextButton(onClick = viewModel::close) { Text("Discard", color = MaterialTheme.colorScheme.error) } },
            dismissButton = { TextButton(onClick = viewModel::keepEditing) { Text("Keep editing") } },
        )
    }
}

@Composable
private fun FormButtons(
    label: String,
    ready: Boolean,
    page: AutomationsPage,
    viewModel: AutomationsViewModel,
    more: @Composable () -> Unit = {},
) {
    ErrorText(page.paneError)
    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        Button(enabled = ready && !page.saving, onClick = viewModel::save) { Text(if (page.saving) "Saving…" else label) }
        TextButton(onClick = viewModel::close) { Text("Cancel") }
        more()
    }
}

// ---- details ----

@Composable
private fun RowDetails(row: AutomationRow, page: AutomationsPage, links: WorkspaceLinks, viewModel: AutomationsViewModel) {
    val busy = row.key in page.busy
    Text(row.title, style = MaterialTheme.typography.titleMedium)
    ErrorText(page.error)
    when (val source = row.source) {
        is AutomationSource.Routine -> RoutineDetails(source.routine)
        is AutomationSource.Watch -> WatchDetails(source.stream, busy, links) { viewModel.finishWatch(source.stream) }
        is AutomationSource.Task -> TaskDetails(source.task)
        // A job opens in its editor.
        is AutomationSource.Job -> Unit
    }
    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        if (row.source !is AutomationSource.Task) {
            OutlinedButton(enabled = !busy, onClick = { viewModel.toggle(row) }) { Text(if (row.on) "Turn off" else "Turn on") }
        }
        cancelActionOf(row.source)?.let { action ->
            TextButton(enabled = !busy, onClick = { viewModel.askToCancel(row) }) { Text(action.label) }
        }
        TextButton(onClick = viewModel::requestClose) { Text("Close") }
    }
}

@Composable
private fun WatchDetails(stream: WorkStream, busy: Boolean, links: WorkspaceLinks, onDone: () -> Unit) {
    MentionText(showInvisible(stream.watchCondition.orEmpty()), links)
    Note(describeWatch(stream))
    stream.waitingOn?.ifEmpty { null }?.let { MentionText("Last check: ${showInvisible(it)}", links, style = MaterialTheme.typography.bodySmall) }
    stream.links.forEach { StreamLink(it, links) }
    Button(enabled = !busy, onClick = onDone) { Text("Done") }
}

/** What the assistant told itself to do. A model wrote it, so it never shows as markdown. */
@Composable
private fun TaskDetails(task: ChatTask) {
    Note(describeTask(task))
    CodeBlock(showInvisible(task.prompt))
}

// ---- forms ----

@Composable
private fun WatchFields(form: WatchForm, set: (WatchForm) -> Unit) {
    OutlinedTextField(
        value = form.title,
        onValueChange = { set(form.copy(title = it)) },
        label = { Text("Name") },
        placeholder = { Text("Release 2.4 is out") },
        singleLine = true,
        modifier = Modifier.fillMaxWidth(),
    )
    OutlinedTextField(
        value = form.condition,
        onValueChange = { set(form.copy(condition = it)) },
        label = { Text("Tell me when") },
        placeholder = { Text("acme/web has a published release tagged v2.4.0") },
        minLines = 3,
        modifier = Modifier.fillMaxWidth(),
    )
    Note("Heads down checks it every hour for 7 days. For another pace, ask the assistant in a chat.")
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun JobFields(job: ScheduledJobInput, specialists: List<Specialist>, set: (ScheduledJobInput) -> Unit) {
    val wide = Modifier.fillMaxWidth()
    OutlinedTextField(
        value = job.name,
        onValueChange = { set(job.copy(name = it)) },
        label = { Text("Name") },
        placeholder = { Text("Morning sweep") },
        singleLine = true,
        modifier = wide,
    )
    OutlinedTextField(
        value = job.cron,
        onValueChange = { set(job.copy(cron = it)) },
        label = { Text("Schedule (cron)") },
        supportingText = {
            Text("Minute, hour, day of month, month and day of week, in the server's local time. 0 9 * * 1-5 is 09:00 on weekdays.")
        },
        singleLine = true,
        modifier = wide,
    )
    FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        for ((label, cron) in CRON_PRESETS) SuggestionChip(onClick = { set(job.copy(cron = cron)) }, label = { Text(label) })
    }
    OutlinedTextField(
        value = job.description.orEmpty(),
        onValueChange = { set(job.copy(description = it.ifEmpty { null })) },
        label = { Text("Description") },
        placeholder = { Text("What this job is for") },
        singleLine = true,
        modifier = wide,
    )
    OutlinedTextField(
        value = job.prompt,
        onValueChange = { set(job.copy(prompt = it)) },
        label = { Text("Prompt") },
        placeholder = { Text("What the agent should do on every run") },
        minLines = 4,
        modifier = wide,
    )
    val target = job.target
    Text("Agent")
    FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        for ((kind, label) in listOf("yarvis" to "Yarvis", "claude-code" to "Claude Code")) {
            FilterChip(
                selected = target.kind == kind,
                // Each kind has its own fields, so the other's don't carry over.
                onClick = { if (target.kind != kind) set(job.copy(target = JobTarget(kind))) },
                label = { Text(label) },
            )
        }
    }
    if (target.kind == "claude-code") {
        ClaudeCodeFields(target) { set(job.copy(target = it)) }
    } else {
        Dropdown("Specialist", target.specialist ?: "Default agent") { close ->
            for (name in listOf(null) + specialists.map { it.name }) {
                DropdownMenuItem(text = { Text(name ?: "Default agent") }, onClick = {
                    close()
                    set(job.copy(target = target.copy(specialist = name)))
                })
            }
        }
    }
    SwitchRow("Run on this schedule", job.enabled) { set(job.copy(enabled = it)) }
}

@Composable
private fun ClaudeCodeFields(target: JobTarget, set: (JobTarget) -> Unit) {
    val wide = Modifier.fillMaxWidth()
    OutlinedTextField(
        value = target.cwd.orEmpty(),
        onValueChange = { set(target.copy(cwd = it)) },
        label = { Text("Working directory") },
        placeholder = { Text("/Users/you/dev/project") },
        singleLine = true,
        modifier = wide,
    )
    OutlinedTextField(
        value = target.model.orEmpty(),
        onValueChange = { set(target.copy(model = it.ifEmpty { null })) },
        label = { Text("Model") },
        placeholder = { Text("default") },
        singleLine = true,
        modifier = wide,
    )
    Row(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalAlignment = Alignment.CenterVertically) {
        Text("Permissions")
        Dropdown("Permissions", target.permissionMode ?: "Claude Code's default") { close ->
            for (mode in listOf(null) + CLAUDE_PERMISSION_MODES) {
                DropdownMenuItem(text = { Text(mode ?: "Claude Code's default") }, onClick = {
                    close()
                    set(target.copy(permissionMode = mode))
                })
            }
        }
    }
    Note(
        "The session runs headless with nobody to answer a permission prompt, so it can only do what this mode allows without asking. " +
            "It starts in this directory as you, and reads the directory's own Claude Code configuration, so point it somewhere you trust.",
    )
    if (target.permissionMode in UNATTENDED_PERMISSION_MODES) {
        Note(
            "This mode asks for nothing at all: on every scheduled run the agent can edit files and run commands in that directory " +
                "unsupervised, including whatever a file it reads there tells it to.",
            color = Amber,
        )
    }
}

/** A job's runs, newest first, each with what the agent said behind it. */
@Composable
private fun RunHistory(pane: Pane.Job, page: AutomationsPage, viewModel: AutomationsViewModel) {
    Row(verticalAlignment = Alignment.CenterVertically) {
        Text("Run history", style = MaterialTheme.typography.titleSmall, modifier = Modifier.weight(1f))
        OutlinedButton(enabled = page.canRun(pane.id), onClick = { viewModel.runNow(pane.id) }) { Text("Run now") }
    }
    pane.notice?.let { Note(it) }
    ErrorText(pane.runsError)
    when {
        pane.runs == null -> if (pane.runsError == null) Note("Loading…")
        pane.runs.isEmpty() -> Note("This job hasn't run yet.")
        else -> pane.runs.forEach { run ->
            Foldable(describeRun(run), key = "run:${run.id}") { CodeBlock(run.error ?: run.output?.ifEmpty { null } ?: "No output.") }
        }
    }
}

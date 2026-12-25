package dev.yarvis.android.ui.headsdown

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyListScope
import androidx.compose.foundation.lazy.items
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.FilterChip
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedCard
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.RadioButton
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.unit.dp
import dev.yarvis.android.api.HeadsDownRoutine
import dev.yarvis.android.ui.Amber
import dev.yarvis.android.ui.tasks.Chip

/** The routines passes take on: which ones the next pass runs, why the rest wait, and a way to turn one on or off or add one. */
internal fun LazyListScope.routines(page: HeadsDownPage, viewModel: HeadsDownViewModel) {
    sectionItem("routines", "Routines")
    val data = page.routines
    if (data == null) {
        pageItem("routines-loading") {
            if (page.routinesError == null) {
                Note("Loading…")
            } else {
                ErrorText("Couldn't load the routines: ${page.routinesError}")
                ReloadButton(page, viewModel)
            }
        }
        return
    }
    val (on, off) = data.routines.partition { it.enabled }
    pageItem("routines-top") {
        ErrorText(page.routinesError?.let { "Couldn't load the routines: $it" })
        if (page.status != null && page.status.run == null) {
            Note("Heads-down mode is off, so no routine runs until you start it or tick Always on in Settings.", color = Amber)
        }
        val next = nextRoutinesLine(data)
        if (next != null) {
            Text(next, style = MaterialTheme.typography.bodyMedium)
        } else {
            Note("Routines per pass is 0 in Settings, so none of them run.", color = Amber)
        }
        Row(Modifier.padding(top = 8.dp), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            if (page.routineForm == null) Button(onClick = { viewModel.setRoutineForm(RoutineForm()) }) { Text("Add routine") }
            ReloadButton(page, viewModel)
        }
        ErrorText(page.actionErrors[ActionKey.ROUTINES])
    }
    page.routineForm?.let { form -> pageItem("routine-form") { AddRoutineForm(form, page, viewModel) } }

    sectionItem("routines-on", "On (${on.size})")
    if (on.isEmpty()) pageItem("no-routines-on") { Note("No routines are on.") }
    items(on, key = { "routine:${it.name}" }) { PageBox { RoutineCard(it, page, viewModel) } }
    if (off.isNotEmpty()) {
        sectionItem("routines-off", "Off (${off.size})")
        pageItem("routines-off-note") {
            Note(
                "Most shipped routines start off because they need setup or reach other people. " +
                    "Open one to read what it does and what it needs before you turn it on.",
            )
        }
        items(off, key = { "routine:${it.name}" }) { PageBox { RoutineCard(it, page, viewModel) } }
    }
    pageItem("routines-end") {
        data.problems.forEach { Note(it.message, color = Amber) }
        Note(
            "Your routines are markdown files in ${data.userDir}. A file with the same name as a shipped one replaces it. " +
                "Press Reload files after editing one.",
            Modifier.padding(top = 8.dp),
        )
    }
}

@Composable
private fun ReloadButton(page: HeadsDownPage, viewModel: HeadsDownViewModel) {
    TextButton(enabled = ActionKey.ROUTINES !in page.busy, onClick = viewModel::reloadRoutines) { Text("Reload files") }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun RoutineCard(routine: HeadsDownRoutine, page: HeadsDownPage, viewModel: HeadsDownViewModel) {
    val busy = ActionKey.ROUTINES in page.busy
    val status = routineStatus(routine)
    Card(Modifier.fillMaxWidth()) {
        Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text(routine.name, style = MaterialTheme.typography.titleSmall, fontFamily = FontFamily.Monospace, modifier = Modifier.weight(1f))
                OutlinedButton(enabled = !busy, onClick = { viewModel.toggleRoutine(routine) }) {
                    Text(if (routine.enabled) "Turn off" else "Turn on")
                }
            }
            FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                if (routine.source == "user") Note("yours")
                Note(describeCadence(routine))
                Chip(
                    status.label,
                    when (status.tone) {
                        RoutineTone.Next -> Emerald
                        RoutineTone.Due -> Amber
                        RoutineTone.Waiting, RoutineTone.Off -> muted
                    },
                )
            }
            Note(routine.description)
            Foldable("What a pass is told to do", key = "routine:${routine.name}") { RoutineDetails(routine, busy, viewModel) }
        }
    }
}

@Composable
private fun RoutineDetails(routine: HeadsDownRoutine, busy: Boolean, viewModel: HeadsDownViewModel) {
    var confirming by rememberSaveable { mutableStateOf(false) }
    Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
        if (routine.enabled) {
            Note(routine.lastDoneAt?.let { "Last done ${relativeToNow(it)}" } ?: "Not done in the last 30 days")
        }
        if (routine.tools.isNotEmpty()) Note("Tools: ${routine.tools.joinToString(", ")}")
        if (routine.config.isNotEmpty()) {
            Note("Settings:\n" + routine.config.entries.joinToString("\n") { (key, value) -> "$key: ${routineConfigValue(value)}" })
        }
        Text(routine.body, style = MaterialTheme.typography.bodySmall)
        if (routine.path != null) {
            Note(routine.path)
            TextButton(enabled = !busy, onClick = { confirming = true }) { Text("Delete file") }
        } else {
            Note(
                "Shipped with Yarvis. To change what it does, save a routine with the same name in your routines folder; it replaces this one.",
            )
        }
    }
    if (confirming) {
        ConfirmDialog(
            "Delete ${routine.path}? If it replaced a shipped routine, the shipped one comes back.",
            "Yes, delete",
            onConfirm = { viewModel.deleteRoutine(routine) },
            onDismiss = { confirming = false },
        )
    }
}

private val NIGHT_CHOICES = listOf("run" to "runs as usual", "slow" to "runs less often", "skip" to "skipped")

/** A new routine, written to the user's routines folder on the server. */
@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun AddRoutineForm(form: RoutineForm, page: HeadsDownPage, viewModel: HeadsDownViewModel) {
    val set = viewModel::setRoutineForm
    val wide = Modifier.fillMaxWidth()
    OutlinedCard(wide) {
        Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
            OutlinedTextField(
                value = form.name,
                onValueChange = { set(form.copy(name = it.lowercase())) },
                label = { Text("Name") },
                placeholder = { Text("check-release") },
                singleLine = true,
                modifier = wide,
            )
            OutlinedTextField(
                value = form.description,
                onValueChange = { set(form.copy(description = it)) },
                label = { Text("Description") },
                placeholder = { Text("One line, shown in this list") },
                singleLine = true,
                modifier = wide,
            )
            Row(verticalAlignment = Alignment.CenterVertically) {
                RadioButton(selected = !form.once, onClick = { set(form.copy(once = false)) })
                OutlinedTextField(
                    value = form.every,
                    onValueChange = { set(form.copy(every = it)) },
                    enabled = !form.once,
                    label = { Text("Repeats every") },
                    supportingText = { Text("Such as 30m, 3h or 1d. 15m to 30d.") },
                    singleLine = true,
                    modifier = Modifier.weight(1f),
                )
            }
            Row(verticalAlignment = Alignment.CenterVertically) {
                RadioButton(selected = form.once, onClick = { set(form.copy(once = true)) })
                Text("Once, on the next pass with room")
            }
            SwitchRow("Working hours only", form.workingHours) { set(form.copy(workingHours = it)) }
            Text("Night shift")
            FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                for ((mode, label) in NIGHT_CHOICES) {
                    FilterChip(selected = form.nightShift == mode, onClick = { set(form.copy(nightShift = mode)) }, label = { Text(label) })
                }
            }
            OutlinedTextField(
                value = form.tools,
                onValueChange = { set(form.copy(tools = it)) },
                label = { Text("Tools it uses (optional)") },
                placeholder = { Text("slack_read_channel, list_events") },
                supportingText = { Text("Comma-separated names from the Tool manager") },
                modifier = wide,
            )
            OutlinedTextField(
                value = form.body,
                onValueChange = { set(form.copy(body = it)) },
                label = { Text("What a pass should do, in your own words") },
                placeholder = {
                    Text(
                        "Read the #releases channel since yesterday and leave me a note in the bell listing what shipped. " +
                            "If nothing shipped, count it as done.",
                    )
                },
                minLines = 4,
                modifier = wide,
            )
            Note(
                "A pass runs this with nobody watching. Anything that reaches other people still waits for your approval. " +
                    "You can also ask the assistant in a chat to write one for you.",
            )
            ErrorText(page.actionErrors[ActionKey.ROUTINE_FORM])
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                Button(enabled = form.ready && ActionKey.ROUTINE_FORM !in page.busy, onClick = viewModel::saveRoutine) { Text("Save routine") }
                TextButton(onClick = { set(null) }) { Text("Cancel") }
            }
        }
    }
}

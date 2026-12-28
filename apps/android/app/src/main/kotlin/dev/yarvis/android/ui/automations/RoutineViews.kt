package dev.yarvis.android.ui.automations

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.material3.FilterChip
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.RadioButton
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import dev.yarvis.android.api.HeadsDownRoutine
import dev.yarvis.android.ui.Amber
import dev.yarvis.android.ui.headsdown.CodeBlock
import dev.yarvis.android.ui.headsdown.Note
import dev.yarvis.android.ui.headsdown.SwitchRow
import dev.yarvis.android.ui.headsdown.relativeToNow

/** What a routine does and where it comes from. */
@Composable
internal fun RoutineDetails(routine: HeadsDownRoutine) {
    Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
        Text(routine.description, style = MaterialTheme.typography.bodyMedium)
        Note(describeRoutine(routine))
        if (routine.heldBy == "retry") Note("Didn't finish last time; tries again ${relativeToNow(routine.dueAt)}.", color = Amber)
        if (routine.tools.isNotEmpty()) Note("Tools: ${routine.tools.joinToString(", ")}")
        if (routine.config.isNotEmpty()) {
            Note("Settings:\n" + routine.config.entries.joinToString("\n") { (key, value) -> "$key: ${routineConfigValue(value)}" })
        }
        Note("What a pass is told to do:")
        CodeBlock(routine.body)
        Note(
            routine.path
                ?: "Shipped with Yarvis. To change what it does, save a routine with the same name in your routines folder; it replaces this one.",
        )
    }
}

private val NIGHT_CHOICES = listOf("run" to "runs as usual", "slow" to "runs less often", "skip" to "skipped")

/** A new routine, written to the user's routines folder on the server. */
@OptIn(ExperimentalLayoutApi::class)
@Composable
internal fun RoutineFields(form: RoutineForm, set: (RoutineForm) -> Unit) {
    val wide = Modifier.fillMaxWidth()
    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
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
    }
}

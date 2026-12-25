package dev.yarvis.android.ui.headsdown

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material3.Button
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.FilterChip
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.onFocusChanged
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dev.yarvis.android.api.HeadsDownConfig
import dev.yarvis.android.ui.Amber
import java.time.LocalTime

private const val DAY_MINUTES = 24 * 60
private const val WEEK_MINUTES = 7 * DAY_MINUTES

/**
 * Which model passes run on, the user's standing guidance, how often it looks
 * at the work, and when the user works. Kept on the server's machine.
 */
@Composable
internal fun HeadsDownSettingsForm(viewModel: HeadsDownSettingsViewModel) {
    val state by viewModel.state.collectAsStateWithLifecycle()
    val draft = state.draft
    if (draft == null) {
        if (state.loadError == null) Note("Loading…") else ErrorText("Couldn't load the settings: ${state.loadError}")
        return
    }
    val edit = viewModel::edit
    Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
        ErrorText(state.loadError?.let { "Couldn't load the settings: $it" })
        Column {
            SwitchRow("Always on", draft.alwaysOn) { on -> edit { it.copy(alwaysOn = on) } }
            Note(
                "Keeps heads-down mode running with no focus, and starts it again after Yarvis restarts. " +
                    "Pause still pauses it. Stop turns this off.",
            )
        }
        ModelPicker(draft, state, edit)
        Column {
            OutlinedTextField(
                value = draft.guidance.orEmpty(),
                onValueChange = { text -> edit { it.copy(guidance = text.take(MAX_GUIDANCE_CHARS).ifEmpty { null }) } },
                label = { Text("Standing guidance") },
                placeholder = {
                    Text("e.g. Don't merge PRs between 9:30 and 16:00 ET. Merging is fine on my personal repos at any time.")
                },
                minLines = 4,
                modifier = Modifier.fillMaxWidth(),
            )
            Note("Every pass follows this, on this machine only. It can't override asking you for approval.")
        }
        PaceFields(draft, viewModel)
        Column {
            SwitchRow("Limit passes per day", draft.maxPassesPerDay != null) { on ->
                edit { it.copy(maxPassesPerDay = if (on) DEFAULT_DAILY_PASSES else null) }
            }
            draft.maxPassesPerDay?.let { limit ->
                NumberField("Most passes in a day", limit, 1..DAY_MINUTES, viewModel) { n -> edit { it.copy(maxPassesPerDay = n) } }
            }
            Note("Once it is reached, no pass runs until midnight, even for a message or an answer.")
        }
        HorizontalDivider()
        NightShiftFields(draft, viewModel)
        HorizontalDivider()
        WorkingHoursFields(draft, viewModel)
        HorizontalDivider()
        AllowedTools(state, viewModel)
        ErrorText(state.actionError)
        Button(enabled = state.canSave, onClick = viewModel::save) { Text("Save") }
    }
}

private typealias Edit = ((HeadsDownConfig) -> HeadsDownConfig) -> Unit

@Composable
private fun ModelPicker(draft: HeadsDownConfig, state: HeadsDownSettingsState, edit: Edit) {
    val choice = ModelChoice(draft, state.providers)
    val unavailable = if (state.providers != null) " (unavailable)" else ""
    val providerLabel = when {
        draft.provider == null -> "Default chat model"
        choice.providerMissing -> draft.provider + unavailable
        else -> state.providers.orEmpty().first { it.id == draft.provider }.let { it.label + if (it.available) "" else " (no key)" }
    }
    Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
        Text("Model passes run on")
        Dropdown("Heads-down provider", providerLabel) { close ->
            DropdownMenuItem(text = { Text("Default chat model") }, onClick = {
                close()
                edit { ModelChoice(it, state.providers).pickProvider(null) }
            })
            for (provider in state.providers.orEmpty()) {
                DropdownMenuItem(
                    text = { Text(provider.label + if (provider.available) "" else " (no key)") },
                    enabled = provider.available,
                    onClick = {
                        close()
                        edit { ModelChoice(it, state.providers).pickProvider(provider.id) }
                    },
                )
            }
        }
        if (draft.provider != null) {
            Dropdown("Heads-down model", draft.model.orEmpty() + if (choice.modelMissing) unavailable else "") { close ->
                for (model in choice.models) {
                    DropdownMenuItem(text = { Text(model.id) }, onClick = {
                        close()
                        edit { it.copy(model = model.id) }
                    })
                }
            }
        }
        if (choice.stale) {
            Note(
                "This model is no longer in the catalogue or its provider has no key, so passes will fail until you pick another.",
                color = Amber,
            )
        }
        Note("Every pass is a full agent turn, so a cheaper model keeps the cost down. The change applies from the next pass.")
    }
}

/** [items] gets a function that closes the menu. */
@Composable
private fun Dropdown(description: String, label: String, items: @Composable (close: () -> Unit) -> Unit) {
    var open by remember { mutableStateOf(false) }
    Box {
        OutlinedButton(onClick = { open = true }, modifier = Modifier.semantics { contentDescription = "$description: $label" }) { Text(label) }
        DropdownMenu(expanded = open, onDismissRequest = { open = false }) { items { open = false } }
    }
}

@Composable
private fun PaceFields(draft: HeadsDownConfig, viewModel: HeadsDownSettingsViewModel) {
    val edit = viewModel::edit
    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        NumberField("Shortest sleep between passes (min)", draft.minSleepMinutes, 1..DAY_MINUTES, viewModel) { n -> edit { it.copy(minSleepMinutes = n) } }
        NumberField("Longest sleep (min)", draft.maxSleepMinutes, 1..DAY_MINUTES, viewModel) { n -> edit { it.copy(maxSleepMinutes = n) } }
        NumberField("Sleep when there's little to do (min)", draft.idleSleepMinutes, 1..DAY_MINUTES, viewModel) { n -> edit { it.copy(idleSleepMinutes = n) } }
        NumberField("You count as away after (min)", draft.userAwayAfterMinutes, 1..WEEK_MINUTES, viewModel) { n -> edit { it.copy(userAwayAfterMinutes = n) } }
        NumberField("Longest a pass may run (min, up to 240)", draft.passTimeoutMinutes, 1..240, viewModel) { n -> edit { it.copy(passTimeoutMinutes = n) } }
        NumberField("Routines per pass (0 for none)", draft.maxRoutinesPerPass, 0..10, viewModel) { n -> edit { it.copy(maxRoutinesPerPass = n) } }
        NumberField("Watch production after a ship's deploy (min, 0 for no minimum)", draft.shipMonitorWindowMinutes, 0..DAY_MINUTES, viewModel) { n ->
            edit { it.copy(shipMonitorWindowMinutes = n) }
        }
        NumberField("Check production every (min, 5 to 240)", draft.shipCheckEveryMinutes, 5..240, viewModel) { n -> edit { it.copy(shipCheckEveryMinutes = n) } }
    }
}

/** Keeps the last number in [range]. Anything else shows as an error, holds Save back, and goes back to it when the field loses focus. */
@Composable
private fun NumberField(label: String, value: Int, range: IntRange, viewModel: HeadsDownSettingsViewModel, onChange: (Int) -> Unit) {
    var text by rememberSaveable(value) { mutableStateOf("$value") }
    val invalid = parseInRange(text, range) == null
    DisposableEffect(invalid) {
        viewModel.setFieldInvalid(label, invalid)
        onDispose { viewModel.setFieldInvalid(label, false) }
    }
    Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
        Text(label, modifier = Modifier.weight(1f))
        OutlinedTextField(
            value = text,
            onValueChange = { typed ->
                text = typed
                parseInRange(typed, range)?.let(onChange)
            },
            isError = invalid,
            singleLine = true,
            keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number),
            modifier = Modifier
                .width(96.dp)
                .semantics { contentDescription = label }
                .onFocusChanged { if (!it.isFocused) text = "$value" },
        )
    }
}

@Composable
private fun NightShiftFields(draft: HeadsDownConfig, viewModel: HeadsDownSettingsViewModel) {
    val edit = viewModel::edit
    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        SwitchRow("Night shift", draft.nightShift != null) { on -> edit { it.copy(nightShift = if (on) DEFAULT_NIGHT_SHIFT else null) } }
        val night = draft.nightShift ?: return@Column
        TimeRange(
            night.start,
            night.end,
            onStart = { time -> edit { it.copy(nightShift = it.nightShift?.copy(start = time)) } },
            onEnd = { time -> edit { it.copy(nightShift = it.nightShift?.copy(end = time)) } },
        )
        NumberField("Shortest sleep at night (min)", draft.nightShiftMinSleepMinutes, 1..DAY_MINUTES, viewModel) { n ->
            edit { it.copy(nightShiftMinSleepMinutes = n) }
        }
        Note("Every day. Passes are further apart, and a routine can slow down or skip these hours with nightShift in its file.")
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun WorkingHoursFields(draft: HeadsDownConfig, viewModel: HeadsDownSettingsViewModel) {
    val edit = viewModel::edit
    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        SwitchRow("Any time is fine to tag people", draft.workingHours == null, viewModel::setAnyTime)
        val hours = draft.workingHours ?: return@Column
        FlowRow(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
            DAY_NAMES.forEachIndexed { day, name ->
                FilterChip(
                    selected = day in hours.days,
                    onClick = { edit { it.copy(workingHours = it.workingHours?.toggling(day)) } },
                    label = { Text(name) },
                )
            }
        }
        TimeRange(
            hours.start,
            hours.end,
            onStart = { time -> edit { it.copy(workingHours = it.workingHours?.copy(start = time)) } },
            onEnd = { time -> edit { it.copy(workingHours = it.workingHours?.copy(end = time)) } },
        )
        Note(
            "Outside these hours it sleeps longer, and doesn't tag anyone or bump review requests. " +
                "An end at or before the start runs past midnight.",
        )
    }
}

/** Two "HH:MM" times, each picked in a dialog. */
@Composable
private fun TimeRange(start: String, end: String, onStart: (String) -> Unit, onEnd: (String) -> Unit) {
    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        Text("From")
        TimeButton("From", start, onStart)
        Text("to")
        TimeButton("To", end, onEnd)
    }
}

@Composable
private fun TimeButton(title: String, value: String, onPick: (String) -> Unit) {
    var picking by rememberSaveable { mutableStateOf(false) }
    OutlinedButton(onClick = { picking = true }) { Text(value) }
    if (picking) {
        TimeDialog(title, parseHhmm(value) ?: LocalTime.MIDNIGHT, onPick = { onPick(hhmm(it)) }, onDismiss = { picking = false })
    }
}

@Composable
private fun AllowedTools(state: HeadsDownSettingsState, viewModel: HeadsDownSettingsViewModel) {
    Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
        Text("MCP tools it may use without asking")
        if (state.allowedTools.isEmpty()) Note("None. Allow one from its approval under Needs you.")
        for (tool in state.allowedTools) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text(tool.name, fontFamily = FontFamily.Monospace, modifier = Modifier.weight(1f))
                TextButton(
                    onClick = { viewModel.removeTool(tool) },
                    modifier = Modifier.semantics { contentDescription = "Stop allowing ${tool.name}" },
                ) { Text("Remove") }
            }
        }
        Note(
            "Auto-approval from the Tool manager is for chats you're watching, so it doesn't apply here, and a tool that changes " +
                "has to be allowed again. A high-risk tool (one that deletes, deploys, merges, runs commands or messages people) " +
                "always asks, even when it is listed here. A tool you confirmed as read on a server you trust runs without being " +
                "listed. Every other MCP tool waits for your approval.",
        )
    }
}

/** How the server's Mac is kept up, and whether heads-down mode does it by itself. */
@Composable
internal fun KeepAwakeForm(viewModel: HeadsDownSettingsViewModel) {
    val state by viewModel.state.collectAsStateWithLifecycle()
    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        state.keepAwake?.let { config ->
            val enabled = !state.savingKeepAwake
            Column {
                SwitchRow("Keep the display on too", config.keepDisplayOn, enabled) { viewModel.saveKeepAwake(config.copy(keepDisplayOn = it)) }
                Note("Otherwise the screen can still turn off and lock while Yarvis keeps working.")
            }
            Column {
                SwitchRow("Keep awake while heads-down mode runs", config.duringHeadsDown, enabled) {
                    viewModel.saveKeepAwake(config.copy(duringHeadsDown = it))
                }
                Note("Turns on by itself while a heads-down run is going, and off once it stops or pauses.")
            }
        }
        ErrorText(state.keepAwakeError)
    }
}

@Composable
internal fun SwitchRow(label: String, checked: Boolean, onChange: (Boolean) -> Unit) = SwitchRow(label, checked, enabled = true, onChange)

@Composable
private fun SwitchRow(label: String, checked: Boolean, enabled: Boolean, onChange: (Boolean) -> Unit) {
    Row(
        Modifier.fillMaxWidth().toggleable(checked, enabled = enabled, role = Role.Switch, onValueChange = onChange),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Text(label, modifier = Modifier.weight(1f))
        Switch(checked = checked, onCheckedChange = null, enabled = enabled)
    }
}

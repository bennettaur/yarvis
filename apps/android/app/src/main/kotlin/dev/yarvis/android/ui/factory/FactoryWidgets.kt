package dev.yarvis.android.ui.factory

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyListScope
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.input.KeyboardCapitalization
import androidx.compose.ui.unit.dp
import dev.yarvis.android.ui.approvals.APPROVAL_ARMING_MS
import dev.yarvis.android.ui.workspaces.openUrl
import kotlinx.coroutines.delay

internal val Amber = Color(0xFFC08A00)
private val Emerald = Color(0xFF10B981)

@Composable
internal fun toneColor(tone: FactoryTone): Color = when (tone) {
    FactoryTone.Waiting -> MaterialTheme.colorScheme.onSurfaceVariant
    FactoryTone.Working -> Amber
    FactoryTone.Good -> Emerald
    FactoryTone.Bad -> MaterialTheme.colorScheme.error
    FactoryTone.Over -> MaterialTheme.colorScheme.outline
}

/** Above the list rather than in it, so a failure shows however far down the user has scrolled. */
@Composable
internal fun PageErrors(loadErrors: List<String>, actionError: String?, onDismiss: () -> Unit) {
    for (error in loadErrors) {
        Text(error, color = MaterialTheme.colorScheme.error, modifier = Modifier.padding(horizontal = 16.dp, vertical = 4.dp))
    }
    actionError?.let { error ->
        Row(Modifier.fillMaxWidth().padding(horizontal = 16.dp), verticalAlignment = Alignment.CenterVertically) {
            Text(error, color = MaterialTheme.colorScheme.error, modifier = Modifier.weight(1f))
            TextButton(onClick = onDismiss) { Text("OK") }
        }
    }
}

@Composable
internal fun Heading(text: String) {
    Text(text, style = MaterialTheme.typography.titleSmall, modifier = Modifier.padding(start = 16.dp, end = 16.dp, top = 16.dp, bottom = 4.dp))
}

@Composable
internal fun Muted(text: String, modifier: Modifier = Modifier) {
    Text(text, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant, modifier = modifier)
}

@Composable
internal fun PrLink(number: Int?, url: String) {
    val context = LocalContext.current
    TextButton(onClick = { openUrl(context, url) }, contentPadding = PaddingValues(horizontal = 4.dp)) { Text(prLabel(number)) }
}

/** A labelled button that opens a list to pick from. */
@Composable
internal fun <T> Choice(label: String, choices: List<T>, chosen: T?, name: (T) -> String, onChoose: (T) -> Unit, modifier: Modifier = Modifier) {
    var open by remember { mutableStateOf(false) }
    val shown = chosen?.let(name) ?: "None"
    Column(modifier) {
        Text(label, style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
        Box {
            OutlinedButton(
                onClick = { open = true },
                enabled = choices.isNotEmpty(),
                modifier = Modifier.semantics { contentDescription = "$label: $shown" },
            ) { Text(shown) }
            DropdownMenu(expanded = open, onDismissRequest = { open = false }) {
                for (choice in choices) {
                    DropdownMenuItem(text = { Text(name(choice)) }, onClick = {
                        open = false
                        onChoose(choice)
                    })
                }
            }
        }
    }
}

/** [requests] with their answers, under a heading. [onPage] is every request the page shows, in all its sections, and [pageErrors] what [PageErrors] shows above them. */
internal fun LazyListScope.requestCards(
    section: String,
    requests: List<ShownRequest>,
    onPage: List<ShownRequest>,
    pageErrors: List<String>,
    inputs: Map<String, RequestInput>,
    answerer: RequestAnswerer,
    serverUrl: String,
) {
    if (requests.isEmpty()) return
    val armingKey = armingKey(onPage, pageErrors, inputs)
    item(key = "requests:$section") { Heading("Waiting on you (${requests.size})") }
    items(requests, key = { "request:${it.request.id}" }) { shown ->
        val id = shown.request.id
        RequestCard(
            shown = shown,
            input = inputs[id] ?: RequestInput(),
            armingKey = armingKey,
            serverUrl = serverUrl,
            onText = { answerer.setText(id, it) },
            onAnswer = { answerer.answer(shown, it) },
        )
    }
}

/** One request with its answers. Its buttons wait again whenever [armingKey] changes, since the cards may have moved. */
@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun RequestCard(
    shown: ShownRequest,
    input: RequestInput,
    armingKey: String,
    serverUrl: String,
    onText: (String) -> Unit,
    onAnswer: (choice: String?) -> Unit,
    modifier: Modifier = Modifier,
) {
    val request = shown.request
    var armed by remember(armingKey) { mutableStateOf(false) }
    LaunchedEffect(armingKey) {
        delay(APPROVAL_ARMING_MS)
        armed = true
    }
    val context = LocalContext.current
    val ready = armed && !input.busy
    Card(modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 4.dp)) {
        Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
            Text(request.title, style = MaterialTheme.typography.titleSmall)
            Muted(remember(request.sourceTitle) { showInvisible(request.sourceTitle) })
            HiddenWarning(request.sourceTitle, subject = "The ticket's title")
            if (request.holdsUp > 1) {
                Text("Holds up ${request.holdsUp} tickets", style = MaterialTheme.typography.bodySmall, color = Amber)
            }
            shown.commit?.let { Muted(reviewedAt(it)) }
            request.body?.takeIf { it.isNotEmpty() }?.let { SpokenText(bodyLabel(request), it) }
            request.checkerNotes?.takeIf { it.isNotEmpty() }?.let { SpokenText(notesSpeaker(request), it) }
            if (endsOneTicket(request)) Muted(ENDS_ONE_TICKET)
            HiddenWarning(request.options.joinToString("\n") { it.label }, subject = "The text on the buttons below")
            FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                for (option in request.options) {
                    val label = showInvisible(option.label) + if (option.recommended) " (recommended)" else ""
                    val enabled = ready && canSend(request, option.label, input.text)
                    if (option.recommended) {
                        Button(enabled = enabled, onClick = { onAnswer(option.label) }) { Text(label) }
                    } else {
                        OutlinedButton(enabled = enabled, onClick = { onAnswer(option.label) }) { Text(label) }
                    }
                }
            }
            OutlinedTextField(
                value = input.text,
                onValueChange = onText,
                label = { Text(if (isQuestion(request)) "Your answer" else "A note for the session") },
                placeholder = { Text(notePlaceholder(request)) },
                keyboardOptions = KeyboardOptions(capitalization = KeyboardCapitalization.Sentences),
                modifier = Modifier.fillMaxWidth(),
            )
            if (isQuestion(request)) {
                Button(enabled = ready && canSend(request, null, input.text), onClick = { onAnswer(null) }) { Text("Send") }
            }
            if (input.needsSignature) {
                Text(NEEDS_SIGNATURE, style = MaterialTheme.typography.bodySmall)
                OutlinedButton(onClick = { openUrl(context, serverUrl) }) { Text("Open in browser") }
            }
            input.error?.let { Text(it, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.error) }
        }
    }
}

/** Says what a rendered page would hide in [text]. [subject] names the text when its place on the page doesn't. */
@Composable
internal fun HiddenWarning(text: String, subject: String = "This") {
    val hidden = remember(text) { hiddenParts(text) }
    if (hidden.isEmpty()) return
    Text("$subject has${hidden.joinToString(", ")}.", style = MaterialTheme.typography.bodySmall, color = Amber)
}

/** Text the app didn't write, or a line holding some, with anything hidden in it pointed out. */
@Composable
internal fun CheckedText(
    text: String,
    modifier: Modifier = Modifier,
    style: TextStyle = MaterialTheme.typography.bodyMedium,
    color: Color = Color.Unspecified,
) {
    Column(modifier) {
        Text(remember(text) { showInvisible(text) }, style = style, color = color)
        HiddenWarning(text)
    }
}

/** Text a session or a reviewer wrote, under a line saying who. */
@Composable
internal fun SpokenText(speaker: String?, text: String) {
    Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
        // A finding's speaker line can hold the reviewer's own words for a file.
        speaker?.let { CheckedText(it, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant) }
        CheckedText(text)
    }
}

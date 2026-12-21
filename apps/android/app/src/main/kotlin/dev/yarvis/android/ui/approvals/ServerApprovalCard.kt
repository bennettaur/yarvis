package dev.yarvis.android.ui.approvals

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.CardColors
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.unit.dp
import dev.yarvis.android.api.ServerApproval
import kotlinx.coroutines.delay

/**
 * How long a card's buttons wait after it first shows, so a card that slides
 * in under a finger mid-tap (the banner, or the Attention list scrolling to a
 * new one) can't be answered by that tap. The web's auto-opened approvals wait
 * the same.
 */
const val APPROVAL_ARMING_MS = 1_200L

/**
 * One server approval with its answers. A signature can also be approved for
 * a while: the quick durations, or a custom number of minutes up to the
 * approval's limit, as on the web.
 */
@OptIn(ExperimentalLayoutApi::class)
@Composable
fun ServerApprovalCard(
    approval: ServerApproval,
    busy: Boolean,
    onAnswer: (approve: Boolean, allowForSecs: Int?) -> Unit,
    modifier: Modifier = Modifier,
    label: String = "Server approval · ${approval.kind}",
    armingMs: Long = APPROVAL_ARMING_MS,
    colors: CardColors = CardDefaults.cardColors(),
) {
    // Not saveable: a card relaid out after a rotation can land under a finger too.
    var armed by remember(approval.id) { mutableStateOf(armingMs <= 0) }
    LaunchedEffect(approval.id, armingMs) {
        if (!armed) {
            delay(armingMs)
            armed = true
        }
    }
    var typedMinutes by rememberSaveable(approval.id) { mutableStateOf("") }
    val enabled = armed && !busy
    val maxMinutes = SigningGrant.maxMinutes(approval)
    val customSecs = SigningGrant.customSecs(typedMinutes, approval)
    val allowCustom = { if (enabled && customSecs != null) onAnswer(true, customSecs) }

    Card(modifier.fillMaxWidth(), colors = colors) {
        Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
            Text(label, style = MaterialTheme.typography.labelMedium)
            Text(approval.summary, style = MaterialTheme.typography.bodyLarge)
            Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) {
                OutlinedButton(enabled = enabled, onClick = { onAnswer(false, null) }) { Text("Deny") }
                Button(enabled = enabled, onClick = { onAnswer(true, null) }) { Text("Approve") }
            }
            if (maxMinutes >= 1) {
                Text("Approve and stop asking for", style = MaterialTheme.typography.labelMedium)
                FlowRow(
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                    verticalArrangement = Arrangement.spacedBy(4.dp),
                    itemVerticalAlignment = Alignment.CenterVertically,
                ) {
                    for (duration in SigningGrant.offered(approval)) {
                        OutlinedButton(enabled = enabled, onClick = { onAnswer(true, duration.secs) }) { Text(duration.label) }
                    }
                }
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalAlignment = Alignment.CenterVertically) {
                    OutlinedTextField(
                        value = typedMinutes,
                        onValueChange = { typedMinutes = it },
                        enabled = enabled,
                        singleLine = true,
                        label = { Text("Custom minutes") },
                        placeholder = { Text("1–$maxMinutes") },
                        keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number, imeAction = ImeAction.Done),
                        keyboardActions = KeyboardActions(onDone = { allowCustom() }),
                        modifier = Modifier.width(160.dp),
                    )
                    OutlinedButton(enabled = enabled && customSecs != null, onClick = allowCustom) {
                        Text("Allow")
                    }
                }
            }
        }
    }
}

package dev.yarvis.android.ui.tools

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Checkbox
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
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
import androidx.compose.ui.unit.dp
import dev.yarvis.android.api.McpServer
import dev.yarvis.android.api.RatedTool
import dev.yarvis.android.ui.Amber
import dev.yarvis.android.ui.factory.HiddenWarning
import dev.yarvis.android.ui.factory.showInvisible
import dev.yarvis.android.ui.headsdown.Emerald
import dev.yarvis.android.ui.headsdown.ErrorText
import dev.yarvis.android.ui.headsdown.Note

/**
 * The risk and server trust of the tool an approval prompt is about, set right
 * there. They decide about later calls, never the one that is waiting.
 */
@Composable
internal fun PromptToolTags(prompt: PromptTool, armed: Boolean, onRisk: (ToolRisk) -> Unit, onTrust: (Boolean) -> Unit) {
    val tool = prompt.tool
    val enabled = armed && !prompt.busy
    Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
        if (tool != null) {
            RiskControl(tool, enabled && prompt.current, onRisk)
            tool.server?.let { TrustControl(it, enabled, onTrust) }
            if (tool.description.isNotEmpty()) {
                HiddenWarning(tool.description, subject = "Its server's description")
                Note(
                    "Its server says: " + remember(tool.description) { showInvisible(tool.description) },
                    Modifier.heightIn(max = 80.dp).verticalScroll(rememberScrollState()),
                )
            }
            if (prompt.current) {
                Note(ratingEffect(tool))
            } else {
                Note("This tool may have changed since the call was made. Set its risk in the Tool manager.", color = Amber)
            }
        } else if (prompt.loaded) {
            Note("Its server no longer lists this tool.", color = Amber)
        }
        ErrorText(prompt.saveError ?: prompt.loadError)
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun RiskControl(tool: RatedTool, enabled: Boolean, onSet: (ToolRisk) -> Unit) {
    val risk = ToolRisk.of(tool.risk) ?: return
    val confirmed = tool.confirmedRisk != null
    var open by remember { mutableStateOf(false) }
    FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp), itemVerticalAlignment = Alignment.CenterVertically) {
        Box {
            OutlinedButton(
                onClick = { open = true },
                enabled = enabled,
                modifier = Modifier.semantics { contentDescription = "Risk of ${tool.name}: ${risk.label}" },
            ) { Text("Risk: ${risk.label}", color = if (risk == ToolRisk.High) MaterialTheme.colorScheme.error else Color.Unspecified) }
            DropdownMenu(expanded = open && enabled, onDismissRequest = { open = false }) {
                for (choice in ToolRisk.entries) {
                    DropdownMenuItem(text = { Text("Risk: ${choice.label}") }, onClick = {
                        open = false
                        if (choice != risk) onSet(choice)
                    })
                }
            }
        }
        Note(if (confirmed) "confirmed" else "suggested", color = if (confirmed) Emerald else Amber)
        riskierSuggestion(tool)?.let { Note("suggested: ${it.label}", color = Amber) }
        if (!confirmed) {
            OutlinedButton(
                onClick = { onSet(risk) },
                enabled = enabled,
                modifier = Modifier.semantics { contentDescription = "Confirm the risk of ${tool.name}" },
            ) { Text("Confirm") }
        }
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun TrustControl(server: McpServer, enabled: Boolean, onSet: (Boolean) -> Unit) {
    FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp), itemVerticalAlignment = Alignment.CenterVertically) {
        Checkbox(
            checked = server.trusted,
            onCheckedChange = onSet,
            enabled = enabled,
            modifier = Modifier.semantics { contentDescription = "Trust ${server.name}" },
        )
        Note(if (server.trusted) "Trusted server" else "Untrusted server", color = if (server.trusted) Emerald else Amber)
        Note(showInvisible(server.address))
    }
}

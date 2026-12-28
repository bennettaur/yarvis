package dev.yarvis.android.ui.workspaces

import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.ListItem
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.LifecycleResumeEffect
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dev.yarvis.android.api.Teammate
import dev.yarvis.android.ui.Amber

@Composable
private fun follow(viewModel: TeammatesViewModel): TeammatesState {
    val state by viewModel.state.collectAsStateWithLifecycle()
    LifecycleResumeEffect(viewModel) {
        viewModel.resume()
        onPauseOrDispose { viewModel.pause() }
    }
    return state
}

/** The workspace's agent team. A phone fits one terminal, so each opens on a page of its own. */
@Composable
fun TeammatesScreen(viewModel: TeammatesViewModel, onOpen: (Teammate) -> Unit, modifier: Modifier = Modifier) {
    val state = follow(viewModel)
    LazyColumn(modifier.fillMaxSize(), contentPadding = PaddingValues(bottom = 24.dp)) {
        state.error?.let { item(key = "error") { Text(it, color = MaterialTheme.colorScheme.error, modifier = Modifier.padding(16.dp)) } }
        val team = state.team
        if (team == null) {
            if (state.error == null) {
                item(key = "loading") {
                    LinearProgressIndicator(Modifier.fillMaxWidth())
                    Text("Loading teammates…", color = MaterialTheme.colorScheme.onSurfaceVariant, modifier = Modifier.padding(16.dp))
                }
            }
            return@LazyColumn
        }
        noTeammatesText(team)?.let {
            item(key = "empty") { Text(it, color = MaterialTheme.colorScheme.onSurfaceVariant, modifier = Modifier.padding(16.dp)) }
        }
        items(team.teammates, key = { it.id }) { teammate ->
            ListItem(
                headlineContent = { Text(teammateName(teammate), maxLines = 1, overflow = TextOverflow.Ellipsis) },
                supportingContent = {
                    Column {
                        Text(teammateStatus(teammate), maxLines = 2, overflow = TextOverflow.Ellipsis)
                        if (teammate.scrolledInTmux) Text(SCROLLED_IN_TMUX, color = Amber)
                    }
                },
                modifier = Modifier.clickable { onOpen(teammate) },
            )
            HorizontalDivider()
        }
    }
}

/** What teammate [id] is doing, above its [terminal]. */
@Composable
fun TeammateScreen(viewModel: TeammatesViewModel, id: String, modifier: Modifier = Modifier, terminal: @Composable (Modifier) -> Unit) {
    val teammate = follow(viewModel).team?.teammates?.find { it.id == id }
    Column(modifier.fillMaxSize()) {
        if (teammate != null) {
            Text(
                teammateStatus(teammate),
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.padding(horizontal = 12.dp),
            )
            if (teammate.scrolledInTmux) {
                Text(
                    SCROLLED_IN_TMUX,
                    style = MaterialTheme.typography.bodySmall,
                    color = Amber,
                    modifier = Modifier.padding(horizontal = 12.dp, vertical = 4.dp).semantics { liveRegion = LiveRegionMode.Polite },
                )
            }
        }
        terminal(Modifier.weight(1f))
    }
}

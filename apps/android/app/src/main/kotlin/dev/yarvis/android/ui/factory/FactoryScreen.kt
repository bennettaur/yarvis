package dev.yarvis.android.ui.factory

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListScope
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.KeyboardArrowDown
import androidx.compose.material.icons.filled.KeyboardArrowUp
import androidx.compose.material3.Button
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedCard
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.pulltorefresh.PullToRefreshBox
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.layout.positionInRoot
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LifecycleResumeEffect
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.repeatOnLifecycle
import dev.yarvis.android.api.FactoryRequest
import dev.yarvis.android.api.FactoryRun
import dev.yarvis.android.api.SlowStay
import dev.yarvis.android.api.StageTime
import dev.yarvis.android.ui.Amber
import dev.yarvis.android.ui.approvals.APPROVAL_ARMING_MS
import dev.yarvis.android.ui.headsdown.Foldable
import dev.yarvis.android.ui.headsdown.rememberArmed
import kotlin.math.roundToLong

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun FactoryScreen(
    viewModel: FactoryViewModel,
    serverUrl: String,
    onOpenRun: (runId: String) -> Unit,
    onOpenShaping: (runId: String) -> Unit,
    modifier: Modifier = Modifier,
) {
    val state by viewModel.state.collectAsStateWithLifecycle()
    val inputs by viewModel.answerer.inputs.collectAsStateWithLifecycle()
    LifecycleResumeEffect(viewModel) {
        viewModel.resume()
        onPauseOrDispose { viewModel.pause() }
    }
    val openShaping by rememberUpdatedState(onOpenShaping)
    val lifecycle = LocalLifecycleOwner.current
    LaunchedEffect(viewModel, lifecycle) {
        lifecycle.repeatOnLifecycle(Lifecycle.State.RESUMED) { viewModel.startedShaping.collect { openShaping(it) } }
    }
    val shown = state.shownRequests.map { request -> shownRequest(request, state.runs?.find { it.id == request.runId }) }
    val pageErrors = state.loadErrorLines + listOfNotNull(state.actionError)
    // An approval banner above the page moves every card when it comes or goes.
    var pageTop by remember { mutableFloatStateOf(0f) }
    val armed = rememberArmed(listOf(armingKey(shown, pageErrors, inputs), state.walk, state.requests.size > 1, pageTop), APPROVAL_ARMING_MS)
    Column(modifier.onGloballyPositioned { pageTop = it.positionInRoot().y }.fillMaxSize().imePadding()) {
        PageErrors(state.loadErrorLines, state.actionError, onDismiss = viewModel::dismissActionError)
        PullToRefreshBox(
            isRefreshing = state.refreshing && !state.loading,
            onRefresh = viewModel::refresh,
            modifier = Modifier.weight(1f).fillMaxWidth(),
        ) {
            LazyColumn(Modifier.fillMaxSize(), contentPadding = PaddingValues(bottom = 24.dp)) {
                requestCards("board", shown, armed, inputs, viewModel.answerer, serverUrl, state.requests.size) { WalkControls(state, viewModel) }
                item(key = "header") { FactoryHeader(state, viewModel) }
                item(key = "form") { QueueFormFields(state, viewModel) }
                if (state.loading) {
                    item(key = "loading") { LinearProgressIndicator(Modifier.fillMaxWidth().padding(16.dp)) }
                } else if (state.runs?.isEmpty() == true) {
                    item(key = "empty") { Muted("Nothing queued yet.", Modifier.padding(16.dp)) }
                }
                board(state, viewModel, onOpenRun)
                if (state.timing.stages.isNotEmpty()) item(key = "times") { StageTimes(state.timing.stages) }
                if (state.skips.isNotEmpty()) item(key = "skips") { FeedSkips(state) }
                shaping(state, viewModel, onOpenShaping)
            }
        }
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun FactoryHeader(state: FactoryState, viewModel: FactoryViewModel) {
    Column(Modifier.padding(horizontal = 16.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
        state.config?.let { config ->
            Row(horizontalArrangement = Arrangement.spacedBy(12.dp), verticalAlignment = Alignment.CenterVertically) {
                OutlinedTextField(
                    value = state.timeLimitDraft ?: config.buildTimeoutMinutes.toString(),
                    onValueChange = viewModel::editTimeLimit,
                    label = { Text("Time limit (min)") },
                    singleLine = true,
                    keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number, imeAction = ImeAction.Done),
                    keyboardActions = KeyboardActions(onDone = { viewModel.saveTimeLimit() }),
                    modifier = Modifier.width(150.dp),
                )
                if (state.timeLimitDraft != null) {
                    TextButton(onClick = viewModel::saveTimeLimit, enabled = !state.busy) { Text("Save") }
                }
                OutlinedButton(onClick = viewModel::togglePaused, enabled = !state.busy) {
                    Text(if (config.paused) "Resume factory" else "Pause factory")
                }
            }
        }
        Muted(INTRO + if (state.config?.paused == true) " Paused: queued tickets wait until you resume." else "")
        if (state.lines.isNotEmpty()) {
            FlowRow(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                for (count in inFlightCounts(state.runs.orEmpty(), state.lines, state.settings?.factoryInFlightWarning)) {
                    val color = if (count.over) Amber else MaterialTheme.colorScheme.onSurfaceVariant
                    Text(count.text, style = MaterialTheme.typography.bodySmall, color = color)
                }
            }
        } else if (state.settings != null) {
            Text(NO_LINES, style = MaterialTheme.typography.bodySmall, color = Amber)
        }
    }
}

private const val INTRO =
    "Queue a GitHub issue, or describe work that has no issue, and the factory builds it: a planner writes acceptance " +
        "criteria, your line approves them or asks you to, then a builder writes the code in a workspace of its own and opens a " +
        "draft PR. A PR reviewer checks it against the criteria and sends fixes back, then a ship stream carries it. It stays a " +
        "draft until you mark it ready and merge it, unless its line merges its own PRs."

private const val NO_LINES =
    "Add a factory line in Settings → Repositories → Factory lines, on the web or in the Mac app, before queueing. A line says " +
        "which repos it builds in, with which harness, and how many at once."

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun QueueFormFields(state: FactoryState, viewModel: FactoryViewModel) {
    val form = state.form
    Column(Modifier.padding(horizontal = 16.dp, vertical = 12.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
        FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
            Choice("Line", state.lines, form.line(state.lines), { it.name }, { line -> viewModel.editForm { it.copy(lineId = line.id) } })
            Choice(
                "Repo",
                form.repoChoices(state.lines, state.repos),
                form.repo(state.lines, state.repos),
                { it.fullName },
                { repo -> viewModel.editForm { it.copy(repoId = repo.id) } },
            )
            Choice("Ticket", TicketKind.entries, form.kind, { it.label }, { kind -> viewModel.editForm { it.copy(kind = kind) } })
        }
        when (form.kind) {
            TicketKind.Issue -> OutlinedTextField(
                value = form.number,
                onValueChange = { text -> viewModel.editForm { it.withNumber(text) } },
                label = { Text("Issue number") },
                placeholder = { Text("123") },
                singleLine = true,
                keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number),
                modifier = Modifier.width(180.dp),
            )
            TicketKind.Description -> {
                OutlinedTextField(
                    value = form.title,
                    onValueChange = { text -> viewModel.editForm { it.withTitle(text) } },
                    label = { Text("Title") },
                    placeholder = { Text("What to build") },
                    singleLine = true,
                    modifier = Modifier.fillMaxWidth(),
                )
                OutlinedTextField(
                    value = form.description,
                    onValueChange = { text -> viewModel.editForm { it.withDescription(text) } },
                    label = { Text("Description") },
                    placeholder = { Text("What it should do, and how you'll know it works") },
                    minLines = 3,
                    maxLines = 10,
                    modifier = Modifier.fillMaxWidth(),
                )
                Muted("On a repo that isn't private, the title and the plan written from it are public once the PR opens.")
            }
        }
        Button(onClick = viewModel::queue, enabled = !state.busy && form.toSend(state.lines, state.repos) != null) { Text("Queue") }
    }
}

private fun LazyListScope.board(state: FactoryState, viewModel: FactoryViewModel, onOpenRun: (runId: String) -> Unit) {
    val runs = state.runs.orEmpty()
    for (lane in boardLanes(runs, state.lines)) {
        item(key = "lane:${lane.key}") { Heading(lane.name) }
        for ((column, inColumn) in lane.columns) {
            item(key = "column:${lane.key}:$column") { Muted(column.label, Modifier.padding(horizontal = 16.dp, vertical = 4.dp)) }
            items(inColumn, key = { "run:${it.id}" }) { run ->
                RunCard(
                    run = run,
                    open = state.requests.filter { it.runId == run.id },
                    slow = state.timing.slow.filter { it.runId == run.id },
                    moves = queueMoves(run, runs),
                    busy = state.busy,
                    onOpen = { onOpenRun(run.id) },
                    onMove = { up -> viewModel.move(run, up) },
                )
            }
        }
    }
}

@Composable
private fun RunCard(
    run: FactoryRun,
    open: List<FactoryRequest>,
    /** Where the run, or a ticket of it, is taking longer than usual. */
    slow: List<SlowStay>,
    moves: QueueMoves?,
    busy: Boolean,
    onOpen: () -> Unit,
    onMove: (up: Boolean) -> Unit,
) {
    val needsYou = open.isNotEmpty()
    val many = hasManyTickets(run)
    OutlinedCard(
        onClick = onOpen,
        modifier = Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 4.dp),
        border = BorderStroke(1.dp, if (needsYou) Amber else MaterialTheme.colorScheme.outlineVariant),
    ) {
        Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(2.dp)) {
            Muted(ticketRef(run))
            Text(showInvisible(run.sourceTitle), maxLines = 2, overflow = TextOverflow.Ellipsis)
            Text(
                waitingOn(run, open),
                style = MaterialTheme.typography.bodySmall,
                color = if (needsYou) Amber else toneColor(tone(run)),
                fontWeight = if (needsYou) FontWeight.Medium else null,
            )
            for (stay in slow) {
                Text("Slower than usual: ${slowNote(stay)}", style = MaterialTheme.typography.bodySmall, color = Amber)
            }
            if (many) {
                for (ticket in currentTickets(run)) {
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        Text(
                            "${shortTicketName(ticket)}: ${ticketLabel(ticket, open.filter { it.ticketId == ticket.id }, run.tickets)}",
                            style = MaterialTheme.typography.bodySmall,
                            color = toneColor(tone(ticket)),
                            modifier = Modifier.weight(1f, fill = false),
                        )
                        ticket.prUrl?.let { PrLink(ticket.prNumber, it) }
                    }
                }
            }
            Row(verticalAlignment = Alignment.CenterVertically) {
                if (!many) run.prUrl?.let { PrLink(run.prNumber, it) }
                if (moves != null) {
                    IconButton(onClick = { onMove(true) }, enabled = !busy && moves.up) {
                        Icon(Icons.Filled.KeyboardArrowUp, contentDescription = "Move up")
                    }
                    IconButton(onClick = { onMove(false) }, enabled = !busy && moves.down) {
                        Icon(Icons.Filled.KeyboardArrowDown, contentDescription = "Move down")
                    }
                }
            }
        }
    }
}

/** Going through the requests one at a time, or back to all of them. */
@Composable
private fun WalkControls(state: FactoryState, viewModel: FactoryViewModel) {
    Row(Modifier.padding(horizontal = 16.dp), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        if (state.walk != null) {
            OutlinedButton(onClick = viewModel::skipRequest) { Text("Skip") }
            OutlinedButton(onClick = viewModel::endWalk) { Text("Show all") }
        } else if (state.requests.size > 1) {
            OutlinedButton(onClick = viewModel::startWalk) { Text("Work through what's on me") }
        }
    }
}

/** How long each line's work took in each stage lately. */
@Composable
private fun StageTimes(stages: List<StageTime>) {
    Column(Modifier.padding(horizontal = 16.dp)) {
        Foldable("Where time goes", key = "stage-times") {
            Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
                Muted("The last 30 days. Waiting for your answer overlaps the stages it happened in.")
                for (line in timesByLine(stages)) {
                    Column {
                        TimesRow(line.name, "Half take under", "Longest", "Times", heading = true)
                        for (row in line.stages) {
                            TimesRow(
                                timedStageLabel(row.stage),
                                formatDuration(row.medianSeconds.roundToLong()),
                                formatDuration(row.longestSeconds.roundToLong()),
                                "${row.stays}",
                            )
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun TimesRow(stage: String, median: String, longest: String, stays: String, heading: Boolean = false) {
    Row(Modifier.fillMaxWidth().padding(vertical = 2.dp), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        Text(
            stage,
            style = MaterialTheme.typography.bodySmall,
            fontWeight = if (heading) FontWeight.Medium else null,
            modifier = Modifier.weight(2f),
        )
        for (value in listOf(median, longest, stays)) {
            Text(
                value,
                style = MaterialTheme.typography.bodySmall,
                color = if (heading) MaterialTheme.colorScheme.onSurfaceVariant else MaterialTheme.colorScheme.onSurface,
                textAlign = TextAlign.End,
                modifier = Modifier.weight(1f),
            )
        }
    }
}

/** The issues each line's feeder last passed over, and why. */
@Composable
private fun FeedSkips(state: FactoryState) {
    var expanded by rememberSaveable { mutableStateOf(false) }
    Column(Modifier.fillMaxWidth()) {
        Row(
            Modifier.fillMaxWidth().clickable(onClickLabel = if (expanded) "Hide" else "Show") { expanded = !expanded }.padding(16.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text("Passed over by feeders (${state.skips.size})", modifier = Modifier.weight(1f))
            Icon(if (expanded) Icons.Filled.KeyboardArrowUp else Icons.Filled.KeyboardArrowDown, contentDescription = null)
        }
        if (!expanded) return@Column
        for (line in state.lines.filter { it.feeder != null }) {
            val skips = state.skips.filter { it.lineId == line.id }
            if (skips.isEmpty()) continue
            Heading(line.name)
            for (skip in skips) {
                Muted("#${skip.number} ${showInvisible(skip.title)} — ${skip.reason}", Modifier.padding(horizontal = 16.dp, vertical = 2.dp))
            }
        }
    }
}

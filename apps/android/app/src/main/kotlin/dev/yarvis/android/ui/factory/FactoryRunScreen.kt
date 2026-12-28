package dev.yarvis.android.ui.factory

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
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListScope
import androidx.compose.foundation.lazy.items
import androidx.compose.material3.Button
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.pulltorefresh.PullToRefreshBox
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.layout.positionInRoot
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.LifecycleResumeEffect
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dev.yarvis.android.api.CriteriaReview
import dev.yarvis.android.api.FactoryPrReview
import dev.yarvis.android.api.FactoryRequest
import dev.yarvis.android.api.FactoryRun
import dev.yarvis.android.api.FactoryRunDetail
import dev.yarvis.android.api.FactoryRunMetrics
import dev.yarvis.android.api.FactoryStep
import dev.yarvis.android.api.FactoryTicket
import dev.yarvis.android.ui.Amber
import dev.yarvis.android.ui.approvals.APPROVAL_ARMING_MS
import dev.yarvis.android.ui.chat.relativeTime
import dev.yarvis.android.ui.headsdown.Foldable
import dev.yarvis.android.ui.headsdown.rememberArmed
import dev.yarvis.android.ui.headsdown.shipStageLabel
import dev.yarvis.android.ui.workspaces.openUrl
import java.time.Instant

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun FactoryRunScreen(
    viewModel: FactoryRunViewModel,
    serverUrl: String,
    onOpenWorkspace: (workspaceId: String) -> Unit,
    onOpenHeadsDown: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val state by viewModel.state.collectAsStateWithLifecycle()
    val inputs by viewModel.answerer.inputs.collectAsStateWithLifecycle()
    LifecycleResumeEffect(viewModel) {
        viewModel.resume()
        onPauseOrDispose { viewModel.pause() }
    }
    val detail = state.detail
    val shown = detail?.let { page -> openRequests(page).map { shownRequest(it, page.run) } }.orEmpty()
    val pageErrors = listOfNotNull(state.loadError, state.actionError)
    // An approval banner above the page moves every card when it comes or goes.
    var pageTop by remember { mutableFloatStateOf(0f) }
    // The run's own rows sit above its cards, so any change to it may move them.
    val armed = rememberArmed(Triple(armingKey(shown, pageErrors, inputs), detail?.run, pageTop), APPROVAL_ARMING_MS)
    val entries = remember(detail) { detail?.let(::timeline).orEmpty() }
    Column(modifier.onGloballyPositioned { pageTop = it.positionInRoot().y }.fillMaxSize().imePadding()) {
        PageErrors(listOfNotNull(state.loadError), state.actionError, onDismiss = viewModel::dismissActionError)
        PullToRefreshBox(
            isRefreshing = state.refreshing,
            onRefresh = viewModel::refresh,
            modifier = Modifier.weight(1f).fillMaxWidth(),
        ) {
            LazyColumn(Modifier.fillMaxSize(), contentPadding = PaddingValues(bottom = 24.dp)) {
                if (state.loading) item(key = "loading") { LinearProgressIndicator(Modifier.fillMaxWidth().padding(16.dp)) }
                if (detail == null) return@LazyColumn
                runPage(detail, shown, entries, armed, state, inputs, viewModel, serverUrl, onOpenWorkspace, onOpenHeadsDown)
            }
        }
    }
}

/** [armed] is false for a moment after anything that may have moved the page's buttons. */
private fun LazyListScope.runPage(
    detail: FactoryRunDetail,
    shown: List<ShownRequest>,
    entries: List<TimelineEntry>,
    armed: Boolean,
    state: FactoryRunState,
    inputs: Map<String, RequestInput>,
    viewModel: FactoryRunViewModel,
    serverUrl: String,
    onOpenWorkspace: (String) -> Unit,
    onOpenHeadsDown: () -> Unit,
) {
    val run = detail.run
    val many = hasManyTickets(run)

    fun requests(section: String, belongs: (FactoryRequest) -> Boolean) =
        requestCards(section, shown.filter { belongs(it.request) }, armed, inputs, viewModel.answerer, serverUrl)

    fun steps(section: String, steps: List<FactoryStep>) {
        if (steps.isEmpty()) return
        item(key = "steps:$section") { Heading("Steps") }
        items(steps, key = { "step:${it.id}" }) { StepRow(it, onOpenWorkspace) }
    }

    item(key = "header") { RunHeader(run, state.busy, armed, viewModel, onOpenHeadsDown) }
    requests("run") { isForWholeRun(run, it.ticketId) }
    if (many) {
        for (ticket in run.tickets) {
            val ticketRequests = shown.map { it.request }.filter { it.ticketId == ticket.id }
            item(key = "ticket:${ticket.id}") {
                TicketHeader(
                    ticket,
                    run.tickets,
                    ticketRequests,
                    canRetry(run, ticket),
                    state.busy,
                    onRetry = { viewModel.retry(ticket) },
                    onOpenHeadsDown = onOpenHeadsDown,
                )
            }
            requests(ticket.id) { it.ticketId == ticket.id }
            steps(ticket.id, run.steps.filter { it.ticketId == ticket.id })
            items(run.prReviews.filter { it.ticketId == ticket.id }, key = { "pr-review:${it.id}" }) {
                PrReviewRow(it, criteriaBefore(run, ticket))
            }
        }
    }
    if (isLive(run)) item(key = "note") { TellRun(state, viewModel) }
    state.problemTicket?.let { ticket -> item(key = "problem") { ReportProblem(run, ticket, state, viewModel) } }
    if (hasCriteriaToShow(run)) item(key = "criteria") { Criteria(run) }
    steps("run", run.steps.filter { isForWholeRun(run, it.ticketId) })
    items(run.criteriaReviews, key = { "criteria-review:${it.id}" }) { CriteriaReviewRow(it) }
    if (!many) items(run.prReviews, key = { "pr-review:${it.id}" }) { PrReviewRow(it, offset = 0) }
    detail.metrics?.let { item(key = "metrics") { Metrics(it) } }
    if (entries.isNotEmpty()) item(key = "timeline") { Heading("Timeline") }
    items(entries, key = { "timeline:${it.key}" }) { TimelineRow(it) }
}

private val RowPadding = Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 4.dp)

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun RunHeader(run: FactoryRun, busy: Boolean, armed: Boolean, viewModel: FactoryRunViewModel, onOpenHeadsDown: () -> Unit) {
    val context = LocalContext.current
    val many = hasManyTickets(run)
    val paused = isPaused(run)
    Column(Modifier.padding(horizontal = 16.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
        CheckedText(run.sourceTitle, style = MaterialTheme.typography.titleMedium)
        FlowRow(horizontalArrangement = Arrangement.spacedBy(12.dp), itemVerticalAlignment = Alignment.CenterVertically) {
            Text(statusLabel(run), style = MaterialTheme.typography.labelLarge, color = toneColor(tone(run)))
            if (paused) Text("Paused", style = MaterialTheme.typography.labelLarge, color = Amber)
            run.lineName?.let { Muted(it) }
            if (!many) run.builderIsolation?.let { Muted("Builder: $it") }
            if (run.tooBig) Text("Too big for one PR", style = MaterialTheme.typography.bodySmall, color = Amber)
        }
        FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp), itemVerticalAlignment = Alignment.CenterVertically) {
            val url = run.sourceUrl
            if (run.sourceKind == "github_issue" && url != null) {
                TextButton(onClick = { openUrl(context, url) }, contentPadding = PaddingValues(0.dp)) { Text(fullTicketRef(run)) }
            } else {
                Muted(fullTicketRef(run))
            }
            if (!many) {
                run.prUrl?.let { PrLink(run.prNumber, it) }
                if (run.workStreamId != null) {
                    TextButton(onClick = onOpenHeadsDown, contentPadding = PaddingValues(horizontal = 4.dp)) {
                        Text("Ship stream" + run.shipStage?.let { ": ${shipStageLabel(it)}" }.orEmpty())
                    }
                }
                if (run.status == "pr_open") run.shippedHeadSha?.let { Muted(reviewedAt(it)) }
            }
        }
        FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
            if (run.status == "queued") {
                OutlinedButton(onClick = { viewModel.move(up = true) }, enabled = !busy) { Text("Move up") }
                OutlinedButton(onClick = { viewModel.move(up = false) }, enabled = !busy) { Text("Move down") }
            }
            if (canPauseOrResume(run)) {
                OutlinedButton(onClick = viewModel::togglePaused, enabled = !busy) {
                    Text(if (paused) "Resume this run" else "Pause this run")
                }
            }
            if (isLive(run)) {
                // It slides to where "Move down" was when a queued run starts.
                OutlinedButton(onClick = viewModel::cancel, enabled = armed && !busy) { Text("Cancel", color = MaterialTheme.colorScheme.error) }
            }
        }
        if (!many) run.error?.let { ErrorText(it) }
    }
}

@Composable
private fun ErrorText(text: String) {
    Text(text, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.error)
}

/** One ticket of a run with several: where it is, its PR, and building it again. [tickets] are all the run's. */
@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun TicketHeader(
    ticket: FactoryTicket,
    tickets: List<FactoryTicket>,
    open: List<FactoryRequest>,
    retryable: Boolean,
    busy: Boolean,
    onRetry: () -> Unit,
    onOpenHeadsDown: () -> Unit,
) {
    val context = LocalContext.current
    Column(Modifier.padding(start = 16.dp, end = 16.dp, top = 20.dp)) {
        Text(ticketName(ticket), style = MaterialTheme.typography.titleSmall)
        FlowRow(horizontalArrangement = Arrangement.spacedBy(12.dp), itemVerticalAlignment = Alignment.CenterVertically) {
            Text(
                ticketLabel(ticket, open, tickets),
                style = MaterialTheme.typography.labelLarge,
                color = if (open.isNotEmpty()) Amber else toneColor(tone(ticket)),
            )
            ticket.builderIsolation?.let { Muted("Builder: $it") }
            if (ticket.status == "pr_open") ticket.shippedHeadSha?.let { Muted(reviewedAt(it)) }
            ticket.trackerUrl?.let { url ->
                TextButton(onClick = { openUrl(context, url) }, contentPadding = PaddingValues(horizontal = 4.dp)) { Text("Tracker item") }
            }
            ticket.prUrl?.let { PrLink(ticket.prNumber, it) }
            if (ticket.shipStage != null) {
                TextButton(onClick = onOpenHeadsDown, contentPadding = PaddingValues(horizontal = 4.dp)) { Text("Ship stream") }
            }
            if (retryable) OutlinedButton(onClick = onRetry, enabled = !busy) { Text("Build it again") }
        }
        ticket.title?.takeIf { it.isNotEmpty() }?.let { title ->
            SpokenText(ticketTitleLead(title), title)
            ticket.scope?.takeIf { it.isNotEmpty() }?.let { CheckedText(it, style = MaterialTheme.typography.bodySmall) }
        }
        ticket.error?.let { ErrorText(it) }
    }
}

@Composable
private fun TellRun(state: FactoryRunState, viewModel: FactoryRunViewModel) {
    Column(Modifier.padding(horizontal = 16.dp, vertical = 12.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
        Text("Tell the run something", style = MaterialTheme.typography.titleSmall)
        OutlinedTextField(
            value = state.note,
            onValueChange = viewModel::setNote,
            label = { Text("Note for the run") },
            minLines = 2,
            maxLines = 8,
            modifier = Modifier.fillMaxWidth(),
        )
        Button(onClick = viewModel::sendNote, enabled = !state.busy && state.note.isNotBlank()) { Text("Send") }
        state.noteResult?.let { Muted(it) }
    }
}

/** Reports a problem with merged work, which queues a new run to fix it. */
@Composable
private fun ReportProblem(run: FactoryRun, ticket: FactoryTicket, state: FactoryRunState, viewModel: FactoryRunViewModel) {
    Column(Modifier.padding(horizontal = 16.dp, vertical = 12.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
        Text("Report a problem", style = MaterialTheme.typography.titleSmall)
        if (hasManyTickets(run)) {
            Choice("Ticket with the problem", mergedTickets(run), ticket, ::ticketName, viewModel::chooseProblemTicket)
        }
        OutlinedTextField(
            value = state.problem.title,
            onValueChange = { text -> viewModel.editProblem { it.copy(title = text) } },
            label = { Text("What's wrong, in a line") },
            singleLine = true,
            modifier = Modifier.fillMaxWidth(),
        )
        OutlinedTextField(
            value = state.problem.details,
            onValueChange = { text -> viewModel.editProblem { it.copy(details = text) } },
            label = { Text("How to see it, and what should happen instead") },
            minLines = 3,
            maxLines = 10,
            modifier = Modifier.fillMaxWidth(),
        )
        Button(onClick = viewModel::reportProblem, enabled = !state.busy && state.problem.title.isNotBlank()) { Text("Queue a fix") }
        state.problemResult?.let { Muted(it) }
    }
}

@Composable
private fun Criteria(run: FactoryRun) {
    Column(Modifier.padding(horizontal = 16.dp, vertical = 12.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
        gateALabel(run)?.let { Muted(it) }
        gateBLabel(run)?.let { Muted(it) }
        Muted(criteriaHeading(run))
        for (group in criteriaGroups(run)) {
            if (group.criteria.isEmpty()) continue
            group.name?.let { Text(it, style = MaterialTheme.typography.labelLarge) }
            group.criteria.forEachIndexed { i, criterion -> CheckedText("${group.start + i}. $criterion") }
        }
        run.refineNotes?.takeIf { it.isNotEmpty() }?.let { SpokenText("The planner's notes:", it) }
        val checks = checksAfterMerge(run)
        if (checks.isNotEmpty()) {
            Muted("What the planner says to check once everything has merged:")
            for (check in checks) Bullet(check)
        }
    }
}

@Composable
private fun StepRow(step: FactoryStep, onOpenWorkspace: (String) -> Unit) {
    Column(RowPadding) {
        CheckedText(stepLine(step), style = MaterialTheme.typography.bodySmall)
        step.workspaceId?.let { id ->
            TextButton(onClick = { onOpenWorkspace(id) }, contentPadding = PaddingValues(0.dp)) { Text("Open workspace") }
        }
    }
}

@Composable
private fun ReviewTitle(title: String, outcome: String, caution: String?) {
    Text("$title: $outcome", style = MaterialTheme.typography.bodySmall, fontWeight = FontWeight.Medium)
    caution?.let { Caution(it) }
}

@Composable
private fun Caution(text: String) = Text(text, style = MaterialTheme.typography.bodySmall, color = Amber)

/** A reviewer asking for a person. The ask is the app's and only the reason is the model's, so only that is labelled. */
@Composable
private fun NeedsHuman(who: String, reason: String?) {
    Caution("The $who wants a person to look")
    reason?.takeIf { it.isNotEmpty() }?.let { SpokenText("The $who's words:", it) }
}

@Composable
private fun CriteriaReviewRow(review: CriteriaReview) {
    Column(RowPadding, verticalArrangement = Arrangement.spacedBy(4.dp)) {
        ReviewTitle(
            reviewTitle(review),
            outcome(review),
            "The planner's checkout had uncommitted changes".takeIf { review.checkoutDirty == true },
        )
        if (review.needsHuman == true) NeedsHuman("checker", review.needsHumanReason)
        if (!review.evidence.isNullOrEmpty()) {
            Muted(evidenceHeading(review))
            for (entry in review.evidence) Bullet(evidenceLine(review, entry))
        }
        for (problem in review.problems.orEmpty()) SpokenText(problemLead(problem, review.subject), problem.detail)
    }
}

/** [offset] is how many of the page's criteria come before the reviewed ticket's. */
@Composable
private fun PrReviewRow(review: FactoryPrReview, offset: Int) {
    Column(RowPadding, verticalArrangement = Arrangement.spacedBy(4.dp)) {
        ReviewTitle(
            "PR review of #${review.prNumber}, round ${review.round}",
            outcome(review) + reviewCost(review),
            "Diff cut short".takeIf { review.diffTruncated == true },
        )
        review.appFlag?.let { Caution(it) }
        for (note in review.ledgerNotes.orEmpty()) Caution(note)
        if (review.needsHuman == true) NeedsHuman("reviewer", review.needsHumanReason)
        if (!review.criteriaResults.isNullOrEmpty()) {
            Muted("The reviewer's evidence, criterion by criterion:")
            for (item in review.criteriaResults) Bullet(criterionLine(item.n + offset, item.met, item.evidence))
        }
        for (finding in review.findings.orEmpty()) SpokenText(findingLead(finding, offset), finding.detail)
        FoldedList(minorExtras(review), ::minorExtrasLabel, key = "minor:${review.id}")
        FoldedList(askedFor(review, offset), ::askedForLabel, key = "asked:${review.id}")
        review.commentsNote?.let { Muted(it) }
    }
}

@Composable
private fun FoldedList(items: List<String>, label: (count: Int) -> String, key: String) {
    if (items.isEmpty()) return
    Foldable(label(items.size), key = key) { Column { for (item in items) Bullet(item) } }
}

@Composable
private fun Bullet(text: String) =
    CheckedText("• $text", style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)

@Composable
private fun Metrics(metrics: FactoryRunMetrics) {
    Column(Modifier.padding(horizontal = 16.dp, vertical = 12.dp), verticalArrangement = Arrangement.spacedBy(2.dp)) {
        Text("Metrics", style = MaterialTheme.typography.titleSmall)
        for ((label, value) in metricRows(metrics)) {
            Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                Muted(label, Modifier.weight(1f))
                Text(value, style = MaterialTheme.typography.bodySmall)
            }
        }
        Muted(metricsFootnote(metrics))
    }
}

@Composable
private fun TimelineRow(entry: TimelineEntry) {
    Column(RowPadding) {
        Text(entry.text, style = MaterialTheme.typography.bodySmall)
        entry.detail?.takeIf { it.isNotEmpty() }?.let {
            CheckedText(it, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
        }
        Muted(relativeTime(entry.at, Instant.now()))
        if (entry.undelivered) Caution("Not delivered yet")
    }
}

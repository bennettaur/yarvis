package dev.yarvis.android.ui.headsdown

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListScope
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.PrimaryScrollableTabRow
import androidx.compose.material3.Surface
import androidx.compose.material3.Tab
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.pulltorefresh.PullToRefreshBox
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.State
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.layout.positionInRoot
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.repeatOnLifecycle
import dev.yarvis.android.api.HeadsDownControl
import dev.yarvis.android.api.HeadsDownRun
import dev.yarvis.android.api.HeadsDownStatus
import dev.yarvis.android.ui.automations.alsoRunsLine
import dev.yarvis.android.ui.workspaces.openUrl
import java.time.LocalTime
import kotlinx.coroutines.launch

/** The Heads down tab, laid out as the web's Heads down page. */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun HeadsDownScreen(
    viewModel: HeadsDownViewModel,
    settings: HeadsDownSettingsViewModel,
    onOpenWorkspace: (id: String, name: String) -> Unit,
    onOpenArtifact: (id: String) -> Unit,
    onOpenAutomations: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val page by viewModel.state.collectAsStateWithLifecycle()
    val live = viewModel.live.collectAsStateWithLifecycle()
    val working by remember { derivedStateOf { live.value != null } }
    val attention by viewModel.attentionState.collectAsStateWithLifecycle()
    val alerts = remember(attention.items) { attention.items.mapNotNull { item -> mergeAnnouncementOf(item)?.let { item to it } } }
    val reviews = remember(attention.items) { attention.items.mapNotNull(::mergeReviewOf).associateBy { it.questionId } }
    // A held merge goes first, as its pop-up does on the web.
    val questions = remember(page.questions, reviews) { page.questions.sortedBy { it.id !in reviews } }

    val openWorkspace by rememberUpdatedState(onOpenWorkspace)
    val openArtifact by rememberUpdatedState(onOpenArtifact)
    val links = remember(page.workspaceNames) {
        WorkspaceLinks(page.workspaceNames, openArtifact = { openArtifact(it) }, open = { id, name -> openWorkspace(id, name) })
    }
    val context = LocalContext.current
    val lifecycle = LocalLifecycleOwner.current
    LaunchedEffect(viewModel, lifecycle) {
        lifecycle.repeatOnLifecycle(Lifecycle.State.RESUMED) {
            launch { viewModel.openUrls.collect { openUrl(context, it) } }
            viewModel.follow()
        }
    }

    val showsMerge = alerts.isNotEmpty() || questions.any { it.id in reviews }
    val armingMs = if (showsMerge) MERGE_ARMING_MS else QUESTION_ARMING_MS
    val cards = remember(page, questions, reviews, alerts, working) { cardsShown(page, questions, reviews, alerts, working) }
    // An approval banner above the page moves every card when it comes or goes. Measured in
    // layout, so the buttons stop one frame after the move.
    var pageTop by remember { mutableFloatStateOf(0f) }
    val armed = rememberArmed(cards to pageTop, armingMs)
    val streamsArmed = rememberArmed(remember(cards, page) { streamsShown(cards, page) } to pageTop, armingMs)
    val listState = rememberLazyListState()
    val tabsIndex = 1 + (if (questions.isEmpty()) 0 else 1 + questions.size) + alerts.size
    // Both saved, so turning the phone doesn't scroll away from what the user was reading.
    var scrolledTab by rememberSaveable { mutableStateOf(page.tab) }
    var scrolledToEnd by rememberSaveable { mutableStateOf(false) }
    LaunchedEffect(page.tab) {
        if (scrolledTab != page.tab) {
            scrolledTab = page.tab
            if (listState.firstVisibleItemIndex > tabsIndex) listState.scrollToItem(tabsIndex)
        }
        if (page.tab == HeadsDownTab.Settings) settings.refresh()
    }
    val conversationLoaded = page.conversation != null
    LaunchedEffect(conversationLoaded) {
        // The newest messages, and the reply box, are at the end.
        if (conversationLoaded && !scrolledToEnd) listState.scrollToItem((listState.layoutInfo.totalItemsCount - 1).coerceAtLeast(0))
        scrolledToEnd = conversationLoaded
    }

    page.headToMark?.let { SafeToShipDialog(it, viewModel) }

    Column(modifier.onGloballyPositioned { pageTop = it.positionInRoot().y }.fillMaxSize().imePadding()) {
        ErrorText(page.loadError, Modifier.padding(horizontal = 16.dp, vertical = 8.dp))
        page.actionErrors[ActionKey.ALLOW_TOOL]?.let { error ->
            Row(Modifier.padding(start = 16.dp, end = 8.dp), verticalAlignment = Alignment.CenterVertically) {
                ErrorText(error, Modifier.weight(1f))
                TextButton(onClick = { viewModel.clearError(ActionKey.ALLOW_TOOL) }) { Text("Dismiss") }
            }
        }
        PullToRefreshBox(
            isRefreshing = page.refreshing && page.status != null,
            onRefresh = viewModel::refresh,
            modifier = Modifier.weight(1f).fillMaxWidth(),
        ) {
            LazyColumn(Modifier.fillMaxSize(), listState, contentPadding = PaddingValues(bottom = 24.dp)) {
                pageItem("header") { RunHeader(page, working, viewModel) }
                if (questions.isNotEmpty()) {
                    sectionItem("needs-you", "Needs you (${questions.size})")
                    items(questions, key = { "question:${it.id}" }) { question ->
                        PageBox { QuestionCard(question, reviews[question.id], page, armed, links, viewModel) }
                    }
                }
                items(alerts, key = { "alert:${it.first.id}" }) { (item, merge) ->
                    PageBox { MergeAlertCard(item, merge, page, armed, links, viewModel) }
                }
                stickyHeader(key = "tabs") { TabBar(page, viewModel::selectTab) }
                when (page.tab) {
                    HeadsDownTab.Overview -> overview(page, live, streamsArmed, links, viewModel, onOpenAutomations)
                    HeadsDownTab.Conversation -> conversation(page, live, links, viewModel)
                    HeadsDownTab.History -> passes(page, live, links, viewModel, limit = null)
                    HeadsDownTab.Settings -> {
                        sectionItem("settings", "Pace, working hours and model")
                        pageItem("settings-form") { HeadsDownSettingsForm(settings) }
                        sectionItem("keep-awake", "Keep awake")
                        pageItem("keep-awake-form") { KeepAwakeForm(settings) }
                    }
                }
            }
        }
    }
}

private fun LazyListScope.overview(
    page: HeadsDownPage,
    live: State<LivePass?>,
    streamsArmed: Boolean,
    links: WorkspaceLinks,
    viewModel: HeadsDownViewModel,
    onOpenAutomations: () -> Unit,
) {
    if (page.autoApprovals.isNotEmpty()) {
        sectionItem("approved", "Approved on its own")
        items(page.autoApprovals, key = { "approved:${it.id}" }) { PageBox { AutoApprovalRow(it) } }
    }
    sectionItem("streams", "Work streams")
    val streams = page.streams
    if (streams.isNullOrEmpty()) {
        pageItem("no-streams") {
            Note(
                if (streams == null && page.loadError == null) {
                    "Loading…"
                } else {
                    "Nothing tracked yet. Plan the work in a chat and the assistant tracks each thread here."
                },
            )
        }
    } else {
        items(streams, key = { "stream:${it.id}" }) { PageBox { StreamCard(it, page, streamsArmed, links, viewModel) } }
    }
    pageItem("also-runs") {
        page.routines?.let { Note(alsoRunsLine(it.routines, page.streams.orEmpty())) }
        ErrorText(page.routinesError?.let { "Couldn't load the routines: $it" })
        TextButton(onClick = onOpenAutomations) { Text("See them in Automations") }
    }
    passes(page, live, links, viewModel, limit = RECENT_PASSES)
    sectionItem("message", "Tell it something")
    pageItem("message-box") {
        MessageBox(ActionKey.MESSAGE, "e.g. When Alex asks if the billing PR is ready, send him the link", page, viewModel)
    }
    items(page.messages.take(RECENT_MESSAGES), key = { "message:${it.id}" }) { PageBox { SentMessage(it) } }
    page.reviewStream?.takeIf { it.slots.isNotEmpty() || it.backlog.isNotEmpty() }?.let { stream ->
        sectionItem("review-stream", "Review stream")
        pageItem("review-stream-list") { ReviewStreamList(stream) }
    }
}

/** An item with the page's side margins. */
internal fun LazyListScope.pageItem(key: String, content: @Composable ColumnScope.() -> Unit) = item(key = key) { PageBox(content) }

internal fun LazyListScope.sectionItem(key: String, title: String) = item(key = "section:$key") {
    Text(
        title,
        style = MaterialTheme.typography.titleSmall,
        color = muted,
        modifier = Modifier.padding(start = 16.dp, end = 16.dp, top = 20.dp, bottom = 4.dp),
    )
}

@Composable
internal fun PageBox(content: @Composable ColumnScope.() -> Unit) =
    Column(Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 4.dp), content = content)

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun TabBar(page: HeadsDownPage, onSelect: (HeadsDownTab) -> Unit) {
    fun count(tab: HeadsDownTab): Int? = when (tab) {
        HeadsDownTab.History -> page.passes?.let { finishedPasses(it).size }
        else -> null
    }
    Surface {
        PrimaryScrollableTabRow(selectedTabIndex = page.tab.ordinal, edgePadding = 8.dp) {
            for (tab in HeadsDownTab.entries) {
                Tab(
                    selected = tab == page.tab,
                    onClick = { onSelect(tab) },
                    text = { Text(tab.label + (count(tab)?.let { " $it" } ?: ""), maxLines = 1, overflow = TextOverflow.Ellipsis) },
                )
            }
        }
    }
}

/** Start, pause and stop heads-down mode, and see when it runs next and when it stops. */
@Composable
private fun RunHeader(page: HeadsDownPage, working: Boolean, viewModel: HeadsDownViewModel) {
    val status = page.status
    Card(Modifier.fillMaxWidth()) {
        Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
            val run = status?.run
            when {
                status == null -> Note(if (page.loadError == null) "Loading…" else "Pull down to try again.")
                run != null -> RunningHeader(status, run, page, working, viewModel)
                else -> StartForm(page, viewModel)
            }
            ErrorText(page.actionErrors[ActionKey.RUN])
        }
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun RunningHeader(status: HeadsDownStatus, run: HeadsDownRun, page: HeadsDownPage, working: Boolean, viewModel: HeadsDownViewModel) {
    val busy = ActionKey.RUN in page.busy
    val paused = run.pausedAt != null
    val tint = if (paused) Sky else Emerald
    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        Dot(tint)
        Text(
            if (run.pausedAt != null) "Paused since ${dateAndTime(run.pausedAt)}" else "Heads down since ${dateAndTime(run.startedAt)}",
            style = MaterialTheme.typography.titleSmall,
            color = tint,
        )
    }
    run.focus?.takeIf { it.isNotEmpty() }?.let { Text(it, style = MaterialTheme.typography.bodyMedium) }
    Note(nextPassLine(status, run, working), color = if (working && !paused) MaterialTheme.colorScheme.primary else muted)
    Note(passesTodayLine(status))
    status.usageToday?.let { usage ->
        Foldable("What they used", key = "usage:today") { Column { usageDetail(usage).forEach { Note(it) } } }
    }
    Note(modelLine(status.model))
    StopTime(run.stopAt, busy, viewModel::setStopTime)
    FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        if (paused) {
            ClearButton(busy) { viewModel.control(HeadsDownControl.Clear) }
        } else {
            OutlinedButton(enabled = !busy && canWake(status, working), onClick = { viewModel.control(HeadsDownControl.Wake) }) {
                Text("Wake up now")
            }
        }
        OutlinedButton(enabled = !busy, onClick = { viewModel.control(if (paused) HeadsDownControl.Resume else HeadsDownControl.Pause) }) {
            Text(if (paused) "Resume" else "Pause")
        }
        OutlinedButton(enabled = !busy, onClick = { viewModel.control(HeadsDownControl.Stop) }) { Text("Stop") }
    }
}

@Composable
private fun Dot(color: Color) = Surface(color = color, shape = CircleShape, modifier = Modifier.size(8.dp)) { Box(Modifier) }

/** When the run stops on its own, and a way to set, change or clear it. */
@Composable
private fun StopTime(stopAt: String?, busy: Boolean, onSet: (LocalTime?) -> Unit) {
    var picking by rememberSaveable { mutableStateOf(false) }
    Row(verticalAlignment = Alignment.CenterVertically) {
        Note(if (stopAt != null) "Stops at ${dateAndTime(stopAt)}" else "Runs until you stop it", Modifier.weight(1f, fill = false))
        TextButton(enabled = !busy, onClick = { picking = true }) { Text(if (stopAt != null) "Change" else "Set stop time") }
        if (stopAt != null) TextButton(enabled = !busy, onClick = { onSet(null) }) { Text("Clear") }
    }
    if (picking) TimeDialog("Stop at", LocalTime.now(), onPick = onSet, onDismiss = { picking = false })
}

@Composable
private fun StartForm(page: HeadsDownPage, viewModel: HeadsDownViewModel) {
    val busy = ActionKey.RUN in page.busy
    var picking by rememberSaveable { mutableStateOf(false) }
    Text(
        "Heads-down mode keeps your work streams moving while you focus elsewhere. It starts work on tickets, " +
            "chases CI and reviews, and asks you only what it has to.",
        style = MaterialTheme.typography.bodyMedium,
    )
    OutlinedTextField(
        value = page.drafts[ActionKey.RUN].orEmpty(),
        onValueChange = { viewModel.setDraft(ActionKey.RUN, it) },
        placeholder = { Text("What should it push on? (optional)") },
        modifier = Modifier.fillMaxWidth(),
    )
    Row(verticalAlignment = Alignment.CenterVertically) {
        val time = page.startStopTime
        TextButton(onClick = { picking = true }) { Text(if (time != null) "Stop at ${hhmm(time)}" else "Stop at (optional)") }
        if (time != null) TextButton(onClick = { viewModel.setStartStopTime(null) }) { Text("Clear") }
    }
    if (picking) TimeDialog("Stop at", page.startStopTime ?: LocalTime.now(), viewModel::setStartStopTime, onDismiss = { picking = false })
    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        Button(enabled = !busy, onClick = viewModel::start) { Text("Go heads down") }
        ClearButton(busy) { viewModel.control(HeadsDownControl.Clear) }
    }
    Note(modelLine(page.status?.model))
}

/** Starts heads-down mode over by dropping its work streams and messages, once the user confirms. */
@Composable
private fun ClearButton(busy: Boolean, onClear: () -> Unit) {
    var confirming by rememberSaveable { mutableStateOf(false) }
    OutlinedButton(enabled = !busy, onClick = { confirming = true }) { Text("Clear old work") }
    if (confirming) {
        ConfirmDialog("Drop all open work streams, messages and questions?", "Yes, clear", onClear, onDismiss = { confirming = false })
    }
}

package dev.yarvis.android.ui.chat

import androidx.activity.compose.BackHandler
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.scrollBy
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListScope
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.Send
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.ArrowDropDown
import androidx.compose.material.icons.filled.Delete
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.AssistChip
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.ExtendedFloatingActionButton
import androidx.compose.material3.FilledIconButton
import androidx.compose.material3.FilledTonalIconButton
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.ListItem
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.pulltorefresh.PullToRefreshBox
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.rotate
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.graphics.vector.path
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.mikepenz.markdown.m3.Markdown
import com.mikepenz.markdown.model.ReferenceLinkHandler
import com.mikepenz.markdown.model.ReferenceLinkHandlerImpl
import com.mikepenz.markdown.model.markdownAnimations
import com.mikepenz.markdown.model.rememberMarkdownState
import dev.yarvis.android.api.ArtifactsApi
import dev.yarvis.android.api.ChatSession
import dev.yarvis.android.api.ToolActivity
import dev.yarvis.android.data.ChatTurns
import dev.yarvis.android.data.PendingApproval
import dev.yarvis.android.ui.artifacts.AppPlace
import dev.yarvis.android.ui.artifacts.ArtifactPane
import dev.yarvis.android.ui.artifacts.ModelLinks
import dev.yarvis.android.ui.artifacts.artifactOf
import dev.yarvis.android.ui.factory.showInvisible
import dev.yarvis.android.ui.headsdown.QUESTION_ARMING_MS
import dev.yarvis.android.ui.headsdown.rememberArmed
import dev.yarvis.android.ui.tools.PromptTool
import dev.yarvis.android.ui.tools.PromptToolTags
import dev.yarvis.android.ui.tools.ToolRisk
import dev.yarvis.android.ui.voice.HandsFreeStatus
import dev.yarvis.android.ui.voice.VoiceControls
import dev.yarvis.android.ui.voice.VoiceSession
import dev.yarvis.android.ui.voice.VoiceStatus
import java.time.Instant
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.booleanOrNull

private const val UNTITLED = "Untitled chat"

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun ChatListScreen(
    viewModel: ChatListViewModel,
    onOpen: (sessionId: String?) -> Unit,
    modifier: Modifier = Modifier,
) {
    val state by viewModel.state.collectAsStateWithLifecycle()
    val replying by viewModel.replying.collectAsStateWithLifecycle()
    // Runs each time the list is shown, and when a turn ends, so a new chat's title and time appear.
    LaunchedEffect(replying) { viewModel.refresh() }
    var olderOpen by rememberSaveable { mutableStateOf(false) }
    val (older, recent) = remember(state.sessions) {
        val now = Instant.now()
        state.sessions.partition { isOlderChat(it.updatedAt, now) }
    }
    Box(modifier.fillMaxSize()) {
        PullToRefreshBox(isRefreshing = state.loading, onRefresh = viewModel::refresh, modifier = Modifier.fillMaxSize()) {
            LazyColumn(Modifier.fillMaxSize(), contentPadding = PaddingValues(bottom = 88.dp)) {
                state.error?.let { error ->
                    item { Text(error, color = MaterialTheme.colorScheme.error, modifier = Modifier.padding(16.dp)) }
                }
                if (!state.loading && state.error == null && state.sessions.isEmpty()) {
                    item { Text("No chats yet.", modifier = Modifier.padding(16.dp), color = MaterialTheme.colorScheme.onSurfaceVariant) }
                }
                chatRows(recent, replying, onOpen, viewModel::askToDelete)
                if (older.isNotEmpty()) {
                    item(key = "older") {
                        ListItem(
                            headlineContent = { Text("Older (${older.size})", style = MaterialTheme.typography.labelLarge) },
                            supportingContent = { Text("No activity for two weeks") },
                            trailingContent = {
                                Icon(
                                    Icons.Filled.ArrowDropDown,
                                    contentDescription = if (olderOpen) "Hide older chats" else "Show older chats",
                                    modifier = Modifier.rotate(if (olderOpen) 180f else 0f),
                                )
                            },
                            modifier = Modifier.clickable { olderOpen = !olderOpen },
                        )
                        HorizontalDivider()
                    }
                    if (olderOpen) chatRows(older, replying, onOpen, viewModel::askToDelete)
                }
            }
        }
        ExtendedFloatingActionButton(
            onClick = { onOpen(null) },
            icon = { Icon(Icons.Filled.Add, contentDescription = null) },
            text = { Text("New chat") },
            modifier = Modifier.align(Alignment.BottomEnd).padding(16.dp),
        )
    }
    state.deletion?.let { DeleteChatDialog(it, onDelete = viewModel::confirmDelete, onDismiss = viewModel::cancelDelete) }
}

private fun LazyListScope.chatRows(
    sessions: List<ChatSession>,
    replying: Set<String>,
    onOpen: (sessionId: String?) -> Unit,
    onDelete: (ChatSession) -> Unit,
) = items(sessions, key = { it.id }) { session ->
    val title = session.title ?: UNTITLED
    ListItem(
        headlineContent = { Text(title, maxLines = 1, overflow = TextOverflow.Ellipsis) },
        supportingContent = { Text(relativeTime(session.updatedAt, Instant.now())) },
        trailingContent = {
            if (session.id in replying) {
                Text("Replying…", style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.primary)
            } else {
                IconButton(onClick = { onDelete(session) }) {
                    Icon(Icons.Filled.Delete, contentDescription = "Delete $title")
                }
            }
        },
        modifier = Modifier.clickable { onOpen(session.id) },
    )
    HorizontalDivider()
}

@Composable
private fun DeleteChatDialog(deletion: ChatDeletion, onDelete: () -> Unit, onDismiss: () -> Unit) {
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text("Delete “${deletion.session.title ?: UNTITLED}”?") },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                Text(
                    "Deletes the chat and its messages for good. Anything Yarvis scheduled to do in this chat is " +
                        "cancelled. Tasks, artifacts and memories made in it are kept.",
                )
                deletion.error?.let { Text(it, color = MaterialTheme.colorScheme.error) }
            }
        },
        confirmButton = {
            TextButton(onClick = onDelete, enabled = !deletion.busy) {
                Text(if (deletion.busy) "Deleting…" else "Delete", color = MaterialTheme.colorScheme.error)
            }
        },
        dismissButton = { TextButton(onClick = onDismiss, enabled = !deletion.busy) { Text("Cancel") } },
    )
}

@Composable
fun ChatThreadScreen(
    viewModel: ChatThreadViewModel,
    voice: VoiceSession,
    artifacts: ArtifactsApi,
    onOpenPlace: (AppPlace) -> Unit,
    modifier: Modifier = Modifier,
) {
    val state by viewModel.state.collectAsStateWithLifecycle()
    val promptTools by viewModel.promptTools.state.collectAsStateWithLifecycle()
    val listState = rememberLazyListState()
    val turn = state.turn
    val messages = state.shownMessages
    val itemCount = messages.size + (if (turn != null) 1 else 0)
    val voiceState = voice.state.collectAsStateWithLifecycle()
    // Derived, so the thread isn't recomposed each time voice starts or stops hearing something.
    val handsFree by remember(voiceState) { derivedStateOf { voiceState.value.handsFree } }
    val canGoHandsFree by remember(voiceState) { derivedStateOf { voiceState.value.canGoHandsFree } }
    // Here rather than in the composer, which hands-free removes.
    var draft by rememberSaveable { mutableStateOf("") }
    if (!handsFree) FollowBottom(listState, itemCount, streamedLength = state.streaming?.length)
    BackHandler(enabled = handsFree) { voice.setHandsFree(false) }

    // The parent consumes its own insets, so this is the only place the keyboard is padded for.
    var short by remember { mutableStateOf(false) }
    val density = LocalDensity.current
    Column(modifier.fillMaxSize().imePadding().onSizeChanged { short = with(density) { it.height.toDp() } < HANDS_FREE_FULL_HEIGHT }) {
        if (!handsFree) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Box(Modifier.weight(1f)) { ModelChip(state, viewModel::chooseModel) }
                TextButton(onClick = { voice.setHandsFree(true) }, enabled = canGoHandsFree) { Text("Hands-free") }
            }
        }
        if (state.loading) LinearProgressIndicator(Modifier.fillMaxWidth())
        // Measured after the composer and the voice controls, so a long approval can't push them off screen.
        Column(Modifier.weight(1f).fillMaxWidth()) {
            // Grouped so the approval bar gets its height first and the status takes its own from the messages.
            Column(Modifier.weight(1f).fillMaxWidth()) {
                if (handsFree) {
                    Column(
                        Modifier.weight(1f).fillMaxWidth(),
                        horizontalAlignment = Alignment.CenterHorizontally,
                        verticalArrangement = Arrangement.Center,
                    ) {
                        HandsFreeStatus(voice, replying = state.running, approvalWaiting = state.approvals.isNotEmpty())
                        if (turn != null && !turn.running) FailedReply(turn.failure.orEmpty(), onRetry = viewModel::retry)
                    }
                } else {
                    Box(Modifier.weight(1f).fillMaxWidth()) {
                        if (itemCount == 0 && !state.loading) {
                            Text(
                                "Ask Yarvis anything: your PRs, your calendar, what's in a workspace.",
                                modifier = Modifier.align(Alignment.Center).padding(32.dp),
                                textAlign = TextAlign.Center,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                        }
                        LazyColumn(
                            state = listState,
                            // Covered by an open artifact, so a screen reader shouldn't read it.
                            modifier = Modifier.fillMaxSize().then(if (state.openArtifact != null) Modifier.clearAndSetSemantics {} else Modifier),
                            contentPadding = PaddingValues(12.dp),
                            verticalArrangement = Arrangement.spacedBy(12.dp),
                        ) {
                            items(messages) { message ->
                                if (message.scheduledTask) {
                                    ScheduledTaskPrompt(message.content)
                                } else {
                                    MessageBubble(message.role, message.content, message.toolCalls, message.spoken, viewModel::openArtifact, onOpenPlace)
                                }
                            }
                            if (turn != null) {
                                item {
                                    if (turn.running) {
                                        WaitingLine(turn)
                                    } else {
                                        FailedReply(turn.failure.orEmpty(), onRetry = viewModel::retry)
                                    }
                                }
                            }
                        }
                        // Over the messages only, so the user can keep talking and answer approvals while reading.
                        state.openArtifact?.let { id ->
                            BackHandler(onBack = viewModel::closeArtifact)
                            Surface(Modifier.fillMaxSize()) {
                                ArtifactPane(artifacts, id, viewModel::openArtifact, onOpenPlace, onClose = viewModel::closeArtifact)
                            }
                        }
                    }
                }
                VoiceStatus(voice)
            }
            (state.error ?: state.notice)?.let { text ->
                Row(Modifier.fillMaxWidth().padding(horizontal = 12.dp), verticalAlignment = Alignment.CenterVertically) {
                    Text(
                        text,
                        color = if (state.error != null) MaterialTheme.colorScheme.error else MaterialTheme.colorScheme.onSurfaceVariant,
                        style = MaterialTheme.typography.bodySmall,
                        modifier = Modifier.weight(1f),
                    )
                    TextButton(onClick = viewModel::dismissMessage) { Text("OK") }
                }
            }
            state.approvals.firstOrNull()?.let { approval ->
                ToolApprovalBar(
                    approval = approval,
                    waiting = state.approvals.size - 1,
                    prompt = approval.mcpTool?.let { promptTools[it] ?: PromptTool() },
                    enabled = state.allowing != approval.id,
                    onAnswer = { approved -> viewModel.answerApproval(approval, approved) },
                    onAlwaysAllow = { headsDownToo -> viewModel.alwaysAllow(approval, headsDownToo) },
                    onRisk = { risk -> approval.mcpTool?.let { viewModel.promptTools.setRisk(it, risk) } },
                    onTrust = { trusted -> approval.mcpTool?.let { viewModel.promptTools.setTrusted(it, trusted) } },
                    largeAnswers = handsFree,
                )
            }
        }
        if (!handsFree) {
            Composer(
                text = draft,
                onText = { draft = it },
                running = state.running,
                onSend = { viewModel.send(it) },
                onStop = {
                    // Otherwise the rest of a reply the user stopped would still be read out.
                    voice.silenceReply()
                    viewModel.stop()
                },
            )
        }
        VoiceControls(
            voice,
            replying = state.running,
            approvalWaiting = state.approvals.isNotEmpty(),
            short = short,
            onStopAll = { voice.stopAll(viewModel::stop) },
        )
    }
}

/**
 * Keeps the newest item in view, but only while the user is already at the
 * bottom, so reading back up isn't yanked down. Whether they are is decided
 * when a scroll of theirs ends, since growing content alone moves the bottom away.
 *
 * A chunk's text is laid out some time after it arrives, once it is parsed. So
 * while a reply streams, the list follows its height as well as its length.
 */
@Composable
private fun FollowBottom(listState: LazyListState, itemCount: Int, streamedLength: Int?) {
    var follow by remember { mutableStateOf(true) }
    val streaming by rememberUpdatedState(streamedLength != null)
    LaunchedEffect(listState) {
        var wasScrolling = true
        snapshotFlow { listState.isScrollInProgress to listState.canScrollForward }.collect { (scrolling, moreBelow) ->
            val scrollEnded = wasScrolling && !scrolling
            wasScrolling = scrolling
            if (scrollEnded) {
                val layout = listState.layoutInfo
                val last = layout.visibleItemsInfo.lastOrNull()
                follow = isNearBottom(
                    itemCount = layout.totalItemsCount,
                    lastVisibleIndex = last?.index ?: -1,
                    lastItemEnd = last?.let { it.offset + it.size } ?: 0,
                    viewportEnd = layout.viewportEndOffset - layout.afterContentPadding,
                    slack = NEAR_BOTTOM_PX,
                )
            }
            // Launched, so a drag that interrupts the scroll doesn't end this collector too.
            if (!scrolling && moreBelow && follow && streaming) launch { listState.scrollBy(PAST_THE_END_PX) }
        }
    }
    LaunchedEffect(itemCount, streamedLength) {
        if (!follow || itemCount == 0) return@LaunchedEffect
        val lastVisible = listState.layoutInfo.visibleItemsInfo.lastOrNull()?.index ?: -1
        if (jumpsToEnd(streaming = streamedLength != null, itemCount = itemCount, lastVisibleIndex = lastVisible)) {
            // scrollBy stops at the end.
            listState.scrollToItem(itemCount - 1)
            listState.scrollBy(PAST_THE_END_PX)
        } else {
            listState.animateScrollToItem(itemCount - 1)
        }
    }
}

private const val NEAR_BOTTOM_PX = 48

/** Hands-free's full-size controls take about 330 dp, and the status above them needs the rest. */
private val HANDS_FREE_FULL_HEIGHT = 440.dp

// More than any reply is tall; the list stops at its end.
private const val PAST_THE_END_PX = 1_000_000f

/** Shows that a reply is on its way and how long it has taken, so a slow one doesn't look stuck. */
@Composable
private fun WaitingLine(turn: ChatTurns.Turn) {
    val tool = turn.runningTool
    val since = turn.toolStarted.takeIf { tool != null } ?: turn.started
    var seconds by remember(since) { mutableLongStateOf(since.elapsedNow().inWholeSeconds) }
    LaunchedEffect(since) {
        while (true) {
            seconds = since.elapsedNow().inWholeSeconds
            delay(1_000)
        }
    }
    Row(
        Modifier.padding(start = 4.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        CircularProgressIndicator(Modifier.size(14.dp), strokeWidth = 2.dp)
        Text(
            waitingLabel(tool?.name, hasText = turn.reply.isNotEmpty(), seconds = seconds),
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
    }
}

@Composable
private fun FailedReply(message: String, onRetry: () -> Unit) {
    Column(Modifier.fillMaxWidth().padding(horizontal = 4.dp)) {
        Text(message, color = MaterialTheme.colorScheme.error, style = MaterialTheme.typography.bodyMedium)
        TextButton(onClick = onRetry) { Text("Retry") }
    }
}

@Composable
private fun ModelChip(state: ThreadState, onChoose: (String, String) -> Unit) {
    var open by remember { mutableStateOf(false) }
    val label = state.providers.firstOrNull { it.id == state.provider }?.let { "${it.label} · ${state.model}" } ?: "No model"
    Box(Modifier.padding(horizontal = 12.dp)) {
        AssistChip(
            onClick = { open = true },
            label = { Text(label, maxLines = 1, overflow = TextOverflow.Ellipsis) },
            trailingIcon = { Icon(Icons.Filled.ArrowDropDown, contentDescription = null) },
        )
        DropdownMenu(expanded = open, onDismissRequest = { open = false }) {
            for (provider in state.providers.filter { it.available }) {
                for (model in provider.models) {
                    DropdownMenuItem(
                        text = { Text("${provider.label} · ${model.id}") },
                        onClick = {
                            open = false
                            onChoose(provider.id, model.id)
                        },
                    )
                }
            }
        }
    }
}

/** A scheduled task's prompt, folded like a tool call so it never looks like something the user typed. */
@Composable
private fun ScheduledTaskPrompt(prompt: String) {
    var expanded by rememberSaveable { mutableStateOf(false) }
    Column(Modifier.fillMaxWidth().padding(horizontal = 4.dp), verticalArrangement = Arrangement.spacedBy(2.dp)) {
        Text(
            (if (expanded) "▾" else "▸") + " Yarvis · scheduled task",
            style = MaterialTheme.typography.labelMedium,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            modifier = Modifier.fillMaxWidth()
                .clickable(onClickLabel = if (expanded) "Hide" else "Show") { expanded = !expanded }
                .padding(vertical = 6.dp),
        )
        if (expanded) Text(showInvisible(prompt), style = MaterialTheme.typography.bodySmall, fontFamily = FontFamily.Monospace)
    }
}

/** The user's messages are bubbles on the right; replies take the full width, without a card. */
@Composable
private fun MessageBubble(
    role: String,
    content: String,
    toolCalls: List<ToolActivity>,
    spoken: Boolean,
    onOpenArtifact: (String) -> Unit,
    onOpenPlace: (AppPlace) -> Unit,
) {
    if (role == "user") {
        Column(Modifier.fillMaxWidth(), horizontalAlignment = Alignment.End) {
            Surface(
                shape = RoundedCornerShape(16.dp),
                color = MaterialTheme.colorScheme.primaryContainer,
                modifier = Modifier.widthIn(max = 320.dp),
            ) {
                Text(content, modifier = Modifier.padding(horizontal = 14.dp, vertical = 10.dp))
            }
            if (spoken) {
                Text("spoken", style = MaterialTheme.typography.labelSmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
            }
        }
    } else {
        Column(Modifier.fillMaxWidth().padding(horizontal = 4.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
            if (toolCalls.isNotEmpty()) ToolActivityList(toolCalls, onOpenArtifact)
            if (content.isNotEmpty()) ModelLinks(untrusted = false, onOpenArtifact, onOpenPlace) { StreamedMarkdown(content) }
        }
    }
}

/**
 * Markdown that may still be growing. The text already shown stays up while the
 * longer version is parsed. The default link handler is made afresh for each
 * [content], since it never forgets the links of the text before.
 */
@Composable
internal fun StreamedMarkdown(content: String, referenceLinkHandler: ReferenceLinkHandler = remember(content) { ReferenceLinkHandlerImpl() }) {
    Markdown(
        rememberMarkdownState(content, retainState = true, referenceLinkHandler = referenceLinkHandler),
        // The default animates each size change, which clips a new line until the animation catches up.
        animations = markdownAnimations(animateTextSize = { this }),
    )
}

/** One compact line per tool call; tapping it shows the result. */
@Composable
internal fun ToolActivityList(calls: List<ToolActivity>, onOpenArtifact: (String) -> Unit) {
    Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
        for (call in calls) {
            var expanded by rememberSaveable(call.id) { mutableStateOf(false) }
            val mark = when (call.status) {
                "ok" -> "✓"
                "error" -> "✗"
                "denied" -> "⊘"
                else -> "…"
            }
            Text(
                "$mark ${call.name}" + (call.durationMs?.let { " · ${it}ms" } ?: "") + (pageFlag(call)?.let { " · ⚠ $it" } ?: ""),
                style = MaterialTheme.typography.labelMedium,
                fontFamily = FontFamily.Monospace,
                modifier = Modifier.clickable { expanded = !expanded },
            )
            if (expanded && call.result != null) {
                Text(call.result, style = MaterialTheme.typography.bodySmall, fontFamily = FontFamily.Monospace)
            }
            if (expanded) {
                artifactOf(call)?.let { id -> TextButton(onClick = { onOpenArtifact(id) }) { Text("Open artifact") } }
            }
        }
    }
}

/**
 * Whether what a waiting call will do can't be read: some of it is [hidden] below the scroll, and what shows is less
 * than one [line] of text. A short window with the keyboard up can leave that little. All in pixels.
 */
internal fun isOutOfSight(hidden: Int, visible: Int, line: Int): Boolean = hidden > 0 && visible < line

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun ToolApprovalBar(
    approval: PendingApproval,
    waiting: Int,
    /** Null for a call that has no rating, such as a built-in's. */
    prompt: PromptTool?,
    enabled: Boolean,
    onAnswer: (Boolean) -> Unit,
    onAlwaysAllow: (headsDownToo: Boolean) -> Unit,
    onRisk: (ToolRisk) -> Unit,
    onTrust: (Boolean) -> Unit,
    largeAnswers: Boolean,
) {
    // The next approval takes this one's place, and reading its tool adds and moves controls,
    // so a second tap could answer a call nobody has read.
    val armed = rememberArmed(approval.id to prompt?.copy(busy = false), QUESTION_ARMING_MS)
    // Approving a new specialist approves its whole file, so none of it starts hidden.
    var expanded by rememberSaveable(approval.id) { mutableStateOf(approval.name == "create_specialist") }
    val scroll = key(approval.id) { rememberScrollState() }
    val line = with(LocalDensity.current) { MaterialTheme.typography.bodySmall.lineHeight.roundToPx() }
    val canApprove = armed && enabled && !isOutOfSight(hidden = scroll.maxValue, visible = scroll.viewportSize, line = line)
    Surface(tonalElevation = 4.dp, modifier = Modifier.fillMaxWidth()) {
        Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
            // An MCP server picks the tool's name. It comes last and is cut when long, so it can't push the server
            // or the answers off screen, or name another server in its place.
            if (approval.server.isNotEmpty()) {
                Text(
                    "Server: ${showInvisible(approval.server)}",
                    style = MaterialTheme.typography.bodySmall,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
            Text(
                (if (waiting > 0) "(+$waiting waiting) " else "") + "Allow ${showInvisible(approval.name).replace('\n', ' ')}?",
                style = MaterialTheme.typography.titleSmall,
                maxLines = 3,
                overflow = TextOverflow.Ellipsis,
            )
            approval.workspace?.let { workspace ->
                Text(
                    "Workspace: ${showInvisible(workspace).replace('\n', ' ')}",
                    style = MaterialTheme.typography.bodySmall,
                    maxLines = 2,
                    overflow = TextOverflow.Ellipsis,
                )
            }
            if (((approval.args as? JsonObject)?.get("fromOutsideContent") as? JsonPrimitive)?.booleanOrNull == true) {
                Text(
                    "This chat has read text other people wrote. Check that this is something you want.",
                    color = MaterialTheme.colorScheme.error,
                    style = MaterialTheme.typography.bodySmall,
                )
            }
            // The answers take their height first, so they stay on screen however long this is.
            key(approval.id) {
                Column(
                    Modifier.weight(1f, fill = false).verticalScroll(scroll),
                    verticalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    // First, so the line that has to show before approving is of the call. The review and the reason
                    // are a model's claims, and could be long enough to push it out of view.
                    approval.args?.toString()?.let(::showInvisible)?.let { args ->
                        val long = args.length > ARGS_PREVIEW_CHARS
                        Text(
                            if (long && !expanded) args.take(ARGS_PREVIEW_CHARS) + "…" else args,
                            style = MaterialTheme.typography.bodySmall,
                            fontFamily = FontFamily.Monospace,
                        )
                        if (long) TextButton(onClick = { expanded = !expanded }) { Text(if (expanded) "Show less" else "Show all") }
                    }
                    approval.decisionReview?.let { Text(showInvisible(it.label), style = MaterialTheme.typography.bodySmall) }
                    approval.reason?.let { Text("The assistant says: ${showInvisible(it)}", style = MaterialTheme.typography.bodySmall) }
                    if (prompt != null) PromptToolTags(prompt, armed, onRisk, onTrust)
                    if (prompt?.canRemember == true) {
                        FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                            OutlinedButton(enabled = canApprove, onClick = { onAlwaysAllow(false) }) { Text("Always allow in chat") }
                            // Heads-down mode asks about a high-risk tool whatever is allowed.
                            if (prompt.tool?.risk != ToolRisk.High.value) {
                                OutlinedButton(enabled = canApprove, onClick = { onAlwaysAllow(true) }) { Text("Always allow in chat and heads-down") }
                            }
                        }
                    }
                }
                if (scroll.maxValue != Int.MAX_VALUE && scroll.canScrollForward) {
                    Text(
                        "Scroll to read the rest",
                        style = MaterialTheme.typography.labelSmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
            }
            val answerSize = if (largeAnswers) Modifier.size(width = 150.dp, height = 64.dp) else Modifier
            Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) {
                OutlinedButton(enabled = armed && enabled, onClick = { onAnswer(false) }, modifier = answerSize) { Text("Deny") }
                Button(enabled = canApprove, onClick = { onAnswer(true) }, modifier = answerSize) { Text("Approve") }
            }
        }
    }
}

private const val ARGS_PREVIEW_CHARS = 600

@Composable
private fun Composer(text: String, onText: (String) -> Unit, running: Boolean, onSend: (String) -> Unit, onStop: () -> Unit) {
    Row(
        Modifier.fillMaxWidth().padding(horizontal = 8.dp, vertical = 6.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        OutlinedTextField(
            value = text,
            onValueChange = onText,
            placeholder = { Text("Message Yarvis") },
            shape = RoundedCornerShape(24.dp),
            modifier = Modifier.weight(1f),
            maxLines = 6,
        )
        if (running) {
            FilledTonalIconButton(onClick = onStop) { Icon(StopIcon, contentDescription = "Stop") }
        } else {
            FilledIconButton(
                enabled = text.isNotBlank(),
                onClick = {
                    onSend(text)
                    onText("")
                },
            ) { Icon(Icons.AutoMirrored.Filled.Send, contentDescription = "Send") }
        }
    }
}

/**
 * Material's "stop" square, drawn here because material-icons-core lacks it and
 * the extended set would add several megabytes for one icon.
 */
private val StopIcon: ImageVector by lazy {
    ImageVector.Builder(name = "Stop", defaultWidth = 24.dp, defaultHeight = 24.dp, viewportWidth = 24f, viewportHeight = 24f)
        .path(fill = SolidColor(Color.Black)) {
            moveTo(6f, 6f)
            horizontalLineToRelative(12f)
            verticalLineToRelative(12f)
            horizontalLineTo(6f)
            close()
        }
        .build()
}
